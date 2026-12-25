//! Gemini-backed production of cached card artifacts.

mod ahead;
mod attempt_archive;
mod cost_accounting;
mod gemini_media;
mod invalidation;
mod metadata;
mod picture_recovery;
mod picture_requests;
mod scene_attempt;
mod soft;
mod sound;
mod visual;

use std::fs;
use std::panic::resume_unwind;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, ScopedJoinHandle};

use anyhow::Result;

use crate::application::{
    CardCorrection, CardMetaGeneration, CardProduction, GenerationCostLedger,
};
use crate::gemini::GeminiAccess;
use crate::generation::manga::NativeOutput;
use crate::languages::LanguageCatalog;
use crate::models::Pace;
use crate::session::{
    Artifact, ArtifactAttempt, ArtifactFile, CardDraft, CardMeta, CardRevision, GenerationCost,
    LanguagePair, SentenceLabelSelection,
};

use ahead::Ahead;
use cost_accounting::CostAccounting;
use metadata::MetadataProduction;
use sound::SoundProduction;
use visual::VisualProduction;
#[cfg(test)]
use visual::production_renderer;

#[cfg(test)]
pub(crate) use invalidation::invalidate_card;
pub(crate) use invalidation::invalidate_draft;

/// Produces card metadata and media through focused Gemini adapters.
#[derive(Clone)]
pub(crate) struct GeminiCardProduction {
    metadata: MetadataProduction,
    visual: VisualProduction,
    sound: SoundProduction,
    ahead: Ahead,
}

impl GeminiCardProduction {
    fn new(
        metadata: MetadataProduction,
        visual: VisualProduction,
        sound: SoundProduction,
        ahead: Ahead,
    ) -> Self {
        Self {
            metadata,
            visual,
            sound,
            ahead,
        }
    }

    /// Compose metadata, visual, and sound production around one Gemini policy.
    #[must_use]
    pub(crate) fn from_gemini(
        cache: PathBuf,
        catalog: LanguageCatalog,
        access: GeminiAccess,
        ledger: Option<Arc<dyn GenerationCostLedger>>,
    ) -> Self {
        Self::from_output(cache, catalog, access, ledger, NativeOutput::Suppress)
    }

    /// Compose production with an explicit policy for native OCR diagnostics.
    #[must_use]
    pub(crate) fn from_output(
        cache: PathBuf,
        catalog: LanguageCatalog,
        access: GeminiAccess,
        ledger: Option<Arc<dyn GenerationCostLedger>>,
        output: NativeOutput,
    ) -> Self {
        let costs = CostAccounting::new(ledger);
        Self::new(
            MetadataProduction::new(cache.clone(), access.clone(), costs.clone()),
            VisualProduction::new(
                cache.clone(),
                catalog,
                access.clone(),
                costs.clone(),
                output,
            ),
            SoundProduction::new(cache.clone(), catalog, access, costs),
            Ahead::new(cache),
        )
    }

    /// Choose which independent steps of one card overlap; by default none do.
    #[must_use]
    pub(crate) fn with_pace(self, pace: Pace) -> Self {
        Self {
            visual: self.visual.with_pace(pace),
            ahead: self.ahead.with_pace(pace),
            ..self
        }
    }

    /// Write the text of a new card, making its voice and scene while the explanation is written.
    ///
    /// All three have finished by the time this returns, so nothing runs on past the step.
    fn generate_with_media(
        &self,
        slot: usize,
        draft: &CardDraft,
    ) -> ArtifactAttempt<(CardMeta, Option<ArtifactFile>)> {
        thread::scope(|scope| {
            let mut started = None;
            let text = self.metadata.generate_announced(
                draft,
                draft.meta_request(),
                Some(slot),
                Some(|meta: &CardMeta| {
                    let revision =
                        CardRevision::new(draft.term(), draft.understanding(), meta.clone());
                    let settled = Arc::new(draft.clone().with_revision(revision, None));
                    let [spoken, drawn] = [settled.clone(), settled.clone()];
                    let voice = scope.spawn(move || self.sound.generate(slot, &spoken));
                    let scene = scope.spawn(move || self.visual.scene(slot, &drawn));
                    started = Some((settled, voice, scene));
                }),
            );
            match started {
                Some((settled, voice, scene)) => {
                    self.ahead
                        .settle(slot, &settled, text, joined(voice), joined(scene))
                }
                None => text,
            }
        })
    }
}

impl CardMetaGeneration for GeminiCardProduction {
    fn generate_card_meta(
        &self,
        term: &str,
        understanding: &str,
        pair: &LanguagePair,
        request: Option<&SentenceLabelSelection>,
    ) -> Result<CardMeta> {
        self.metadata
            .generate(term, understanding, pair, request, None)
            .into_result()
            .map(|(meta, _file)| meta)
    }
}

impl CardCorrection for GeminiCardProduction {
    fn correct_card(
        &self,
        draft: &CardDraft,
        comment: &str,
        pair: &LanguagePair,
    ) -> Result<CardRevision> {
        self.metadata
            .correct(draft, comment, pair, None)
            .into_result()
    }

    fn correct_card_accounted(
        &self,
        draft: &CardDraft,
        comment: &str,
        pair: &LanguagePair,
    ) -> ArtifactAttempt<CardRevision> {
        self.metadata.correct(draft, comment, pair, None)
    }
}

impl CardProduction for GeminiCardProduction {
    fn generate_draft_meta_in(
        &self,
        slot: usize,
        draft: &CardDraft,
    ) -> ArtifactAttempt<(CardRevision, Option<ArtifactFile>)> {
        self.ahead.forget(slot);
        if draft.rewrite().is_some() {
            return self.metadata.rewrite(draft, slot);
        }
        let term = draft.term().to_string();
        let understanding = draft.understanding().to_string();
        if self.ahead.allows(draft) {
            self.generate_with_media(slot, draft)
        } else {
            self.metadata
                .generate_draft(draft, draft.meta_request(), Some(slot))
        }
        .map(|(meta, file)| (CardRevision::new(term, understanding, meta), file))
    }

    fn generate_scene_in(&self, slot: usize, draft: &CardDraft) -> ArtifactAttempt<ArtifactFile> {
        self.ahead
            .take(slot, draft, Artifact::Scene)
            .unwrap_or_else(|| self.visual.scene(slot, draft))
    }

    fn generate_picture_in(&self, slot: usize, draft: &CardDraft) -> ArtifactAttempt<ArtifactFile> {
        self.visual.picture(slot, draft)
    }

    fn generate_sound_in(&self, slot: usize, draft: &CardDraft) -> ArtifactAttempt<ArtifactFile> {
        self.ahead
            .take(slot, draft, Artifact::Sound)
            .unwrap_or_else(|| self.sound.generate(slot, draft))
    }

    fn store_card_meta(
        &self,
        term: &str,
        understanding: &str,
        pair: &LanguagePair,
        meta: &CardMeta,
    ) -> Result<ArtifactFile> {
        self.metadata.store(term, understanding, pair, meta)
    }
}

#[cfg(test)]
pub(crate) use picture_requests::reserve_picture_request;
pub use picture_requests::restart_picture_request_series;

/// Take over what a finished thread returned, or the panic that ended it.
fn joined<T>(thread: ScopedJoinHandle<'_, T>) -> T {
    match thread.join() {
        Ok(returned) => returned,
        Err(panic) => resume_unwind(panic),
    }
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format_unit(bytes, 1024, "KB")
    } else {
        format_unit(bytes, 1024 * 1024, "MB")
    }
}

fn artifact_file(
    filename: String,
    path: PathBuf,
    cached: bool,
    cost: Option<GenerationCost>,
) -> ArtifactFile {
    let size = fs::metadata(&path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let file = ArtifactFile::new(filename, path, format_size(size), cached);
    match cost {
        Some(cost) => file.with_cost(cost),
        None => file,
    }
}

fn format_unit(bytes: u64, unit: u64, suffix: &str) -> String {
    let whole = bytes / unit;
    let tenth = bytes % unit * 10 / unit;
    format!("{whole}.{tenth} {suffix}")
}

#[cfg(test)]
mod tests;
