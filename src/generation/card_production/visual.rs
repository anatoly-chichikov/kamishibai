//! Scene composition and manga rendering for one card.

use std::path::PathBuf;

use anyhow::{Result, anyhow};

use super::attempt_archive::{archived_reply, archived_sequence, latest_verdict};
use super::cost_accounting::{
    AccountingHealth, CostAccounting, CostRecorder, attach_scene_cost, visual_costs,
};
use super::gemini_media::{GeminiRecall, GeminiTextGate, MeteredGemini, PacedRecall};
use super::picture_recovery::{
    LocalImageRejection, NoopProgress, PictureRecovery, render_recomposition_with_fallback,
};
use super::picture_requests::{RequestCountingImage, load_picture_request_counter};
use super::scene_attempt::{
    ReservedScene, load_scene_attempt, reserve_scene_attempt, scene_attempt_cursor,
};
use super::{artifact_file, soft};
use crate::gemini::GeminiAccess;
use crate::generation::artifact_cache::{
    Cache, ILLUSTRATION_FILE, IMAGE_ATTEMPTS_DIRECTORY, SCENE_FILE, VISUAL_LOCK_TIMEOUT,
    hold_visuals,
};
use crate::generation::manga::{
    BorderDetector, HiddenRecall, Illustration, ImageSource, MangaRenderRejection, MangaRenderer,
    NativeOutput, RecallCard, RecallJudge, ShownRecall,
};
use crate::generation::{SceneComposer, SceneMode, VisualFailure, VisualResult, visual_revision};
use crate::languages::LanguageCatalog;
use crate::models::Pace;
use crate::session::{
    ARTIFACT_ATTEMPT_CEILING, Artifact, ArtifactAttempt, ArtifactFile, CardCell, CardDraft,
    StateFailure,
};

const IMAGE_ATTEMPTS_PER_ARTIFACT: usize = 1;

/// Scene-attempt fallback plus recovery switches for one visual pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VisualPass {
    fallback: u8,
    recompose: bool,
    salvage: bool,
}

/// Reserved scene attempt plus terminal-salvage switch for one renderer build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RenderControls {
    scene_attempt: u8,
    previous: Option<u8>,
    salvage: bool,
    mode: SceneMode,
}

type GeminiIllustration =
    Illustration<ReservedScene<SceneComposer<MeteredGemini>>, MangaRenderer<PacedRecall>>;

/// Produces scenes and pictures while preserving visual recovery state.
#[derive(Clone)]
pub(super) struct VisualProduction {
    cache: PathBuf,
    catalog: LanguageCatalog,
    access: GeminiAccess,
    state: VisualState,
}

#[derive(Clone)]
struct VisualState {
    pictures: PictureRecovery,
    costs: CostAccounting,
    output: NativeOutput,
    pace: Pace,
}

impl VisualState {
    fn new(costs: CostAccounting, output: NativeOutput) -> Self {
        Self {
            pictures: PictureRecovery::default(),
            costs,
            output,
            pace: Pace::in_turn(),
        }
    }
}

impl VisualProduction {
    /// Bind visual production to languages, Gemini, cache, and accounting.
    #[must_use]
    pub(super) fn new(
        cache: PathBuf,
        catalog: LanguageCatalog,
        access: GeminiAccess,
        costs: CostAccounting,
        output: NativeOutput,
    ) -> Self {
        Self {
            cache,
            catalog,
            access,
            state: VisualState::new(costs, output),
        }
    }

    /// Choose whether the checks of one picture run side by side.
    #[must_use]
    pub(super) fn with_pace(self, pace: Pace) -> Self {
        Self {
            state: VisualState { pace, ..self.state },
            ..self
        }
    }

    /// Compose a scene attributed to one stable card slot.
    pub(super) fn scene(&self, slot: usize, draft: &CardDraft) -> ArtifactAttempt<ArtifactFile> {
        match self.cached_previous(draft, Artifact::Scene) {
            Ok(Some(file)) => return ArtifactAttempt::unmetered(Ok(file)),
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
            Ok(None) => {}
        }
        let cache = match self.cell(draft).cache().visual(visual_revision()) {
            Ok(cache) => cache,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let _guard = match cache.hold_visual(VISUAL_LOCK_TIMEOUT) {
            Ok(guard) => guard,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let attempt = self.generate(
            slot,
            draft,
            Artifact::Scene,
            VisualPass {
                fallback: draft.artifacts().scene().tally().done(),
                recompose: false,
                salvage: false,
            },
            |illustration, sentence, target, progress, _accounting, _mode| {
                illustration.scene_only_observed(sentence, target, progress)
            },
        );
        match self.cell(draft).cache().visual(visual_revision()) {
            Ok(cache) => archived_reply(attempt, &cache),
            Err(_) => attempt,
        }
    }

    /// Render a picture attributed to one stable card slot.
    pub(super) fn picture(&self, slot: usize, draft: &CardDraft) -> ArtifactAttempt<ArtifactFile> {
        match self.cached_previous(draft, Artifact::Picture) {
            Ok(Some(file)) => return ArtifactAttempt::unmetered(Ok(file)),
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
            Ok(None) => {}
        }
        let cache = match self.cell(draft).cache().visual(visual_revision()) {
            Ok(cache) => cache,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let _guard = match cache.hold_visual(VISUAL_LOCK_TIMEOUT) {
            Ok(guard) => guard,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let gentle = self.gentle();
        if gentle && let Err(error) = soft::restore(&cache).map_err(StateFailure::new) {
            return ArtifactAttempt::unmetered(Err(error.into()));
        }
        let key = cache.path();
        if self
            .access
            .client()
            .is_ok_and(|client| client.look().manual())
            && let Err(error) =
                crate::generation::manga::guard_image_requests(&key.join(IMAGE_ATTEMPTS_DIRECTORY))
        {
            return ArtifactAttempt::unmetered(Err(error));
        }
        let done = draft.artifacts().picture().tally().done();
        let recover = match self.state.pictures.prepare(key.as_path(), done) {
            Ok(recover) => recover,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let cursor = match scene_attempt_cursor(&cache, draft.artifacts().scene().tally().done())
            .map_err(|error| StateFailure::new(error).into())
        {
            Ok(cursor) => cursor,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let recover = match if gentle {
            soft::recompose(&cache).map_err(|error| StateFailure::new(error).into())
        } else {
            Ok(false)
        } {
            Ok(soft) => {
                soft || cache.exists(crate::generation::artifact_cache::SCENE_FILE)
                    && cursor.recompose(recover)
            }
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let archived = archived_sequence(&cache);
        let requests = match load_picture_request_counter(&cache) {
            Ok(counter) => counter.series_requests.unwrap_or(counter.requests),
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let salvage = done.saturating_add(1) >= ARTIFACT_ATTEMPT_CEILING
            || requests >= u32::from(ARTIFACT_ATTEMPT_CEILING);
        let attempt = if recover {
            let fallback_cache = cache.clone();
            self.generate(
                slot,
                draft,
                Artifact::Picture,
                VisualPass {
                    fallback: draft.artifacts().scene().tally().done(),
                    recompose: true,
                    salvage,
                },
                move |illustration, sentence, target, progress, accounting, mode| {
                    render_recomposition_with_fallback(
                        &fallback_cache,
                        accounting,
                        progress,
                        |progress| {
                            illustration
                                .picture_with_recomposed_scene_observed(sentence, target, progress)
                        },
                        |progress| illustration.picture_only_observed(sentence, target, progress),
                        |error| {
                            matches!(error, VisualFailure::Failed(error) if !error.is::<StateFailure>())
                                && mode == SceneMode::Stock
                        },
                        |error| matches!(error, VisualFailure::Failed(error) if error.is::<StateFailure>()),
                    )
                },
            )
        } else {
            self.generate(
                slot,
                draft,
                Artifact::Picture,
                VisualPass {
                    fallback: draft.artifacts().scene().tally().done(),
                    recompose: false,
                    salvage,
                },
                |illustration, sentence, target, progress, _accounting, _mode| {
                    illustration.picture_only_observed(sentence, target, progress)
                },
            )
        };
        let local_rejection = attempt
            .error()
            .and_then(|error| error.downcast_ref::<MangaRenderRejection>())
            .map(|rejection| LocalImageRejection::from_category(rejection.category()));
        if let Err(error) = self
            .state
            .pictures
            .observe(key.as_path(), done, local_rejection)
        {
            return ArtifactAttempt::unmetered(Err(error));
        }
        judged(attempt, &cache, archived)
    }

    fn cached_previous(
        &self,
        draft: &CardDraft,
        artifact: Artifact,
    ) -> Result<Option<ArtifactFile>> {
        if draft.meta().is_none() {
            return Ok(None);
        }
        let cell = self.cell(draft).cache();
        let previous = cell.previous_visual()?;
        let filename = match artifact {
            Artifact::Scene if cell.visual_for_read()? == previous => SCENE_FILE,
            Artifact::Picture
                if draft
                    .artifacts()
                    .scene()
                    .file()
                    .is_some_and(|file| file.path() == previous.path().join(SCENE_FILE)) =>
            {
                ILLUSTRATION_FILE
            }
            _ => return Ok(None),
        };
        let current = cell.visual(visual_revision())?;
        let _guards = hold_visuals(vec![previous.clone(), current.clone()], VISUAL_LOCK_TIMEOUT)?;
        match artifact {
            Artifact::Scene if cell.visual_for_read()? != previous => return Ok(None),
            Artifact::Picture
                if !current.accepts_previous_visual() || !previous.visual_complete() =>
            {
                return Err(StateFailure::new(anyhow!(
                    "previous visual for card '{}' changed between scene and picture",
                    draft.term()
                ))
                .into());
            }
            _ => {}
        }
        Ok(Some(artifact_file(
            String::from(filename),
            previous.path().join(filename),
            true,
            None,
        )))
    }

    fn generate<F>(
        &self,
        slot: usize,
        draft: &CardDraft,
        artifact: Artifact,
        pass: VisualPass,
        render: F,
    ) -> ArtifactAttempt<ArtifactFile>
    where
        F: FnOnce(
            &GeminiIllustration,
            &str,
            &str,
            &mut NoopProgress,
            &AccountingHealth,
            SceneMode,
        ) -> VisualResult<(String, bool)>,
    {
        let Some(meta) = draft.meta() else {
            return ArtifactAttempt::unmetered(Err(anyhow!(
                "meta must be ready before {}",
                artifact.label()
            )));
        };
        let learning = draft.pair().learning();
        let cache = match self.cell(draft).cache().visual(visual_revision()) {
            Ok(cache) => cache,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let accounting = AccountingHealth::default();
        let scene_costs = self.state.costs.guarded(
            cache.clone(),
            Artifact::Scene,
            Some(slot),
            accounting.clone(),
        );
        let picture_costs = self.state.costs.guarded(
            cache.clone(),
            Artifact::Picture,
            Some(slot),
            accounting.clone(),
        );
        let gentle = self.gentle();
        let mode = match if gentle {
            soft::mode(&cache)
        } else {
            Ok(SceneMode::Stock)
        } {
            Ok(mode) => mode,
            Err(VisualFailure::Failed(error)) => return ArtifactAttempt::unmetered(Err(error)),
            Err(error @ VisualFailure::NotSent) => {
                return ArtifactAttempt::unmetered(Err(error.into_error()));
            }
            Err(error @ VisualFailure::Refused { .. }) => {
                return ArtifactAttempt::unmetered(Err(error.into())).with_fault(
                    crate::session::AttemptFault::new(
                        "moderation",
                        "moderation refused the soft scene",
                        None,
                        None,
                    ),
                );
            }
        };
        let previous =
            match load_scene_attempt(&cache).map_err(|error| StateFailure::new(error).into()) {
                Ok(previous) => previous,
                Err(error) => return ArtifactAttempt::unmetered(Err(error)),
            };
        let scene_attempt =
            match reserve_scene_attempt(&cache, artifact, pass.fallback, pass.recompose) {
                Ok(attempt) => attempt,
                Err(error) => return ArtifactAttempt::unmetered(Err(error)),
            };
        let illustration = match self.illustration(
            draft,
            cache.clone(),
            scene_costs.clone(),
            picture_costs.clone(),
            RenderControls {
                scene_attempt,
                previous,
                salvage: pass.salvage,
                mode,
            },
            accounting.clone(),
        ) {
            Ok(illustration) => illustration,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let pictures = match super::picture_requests::picture_request_total(&cache) {
            Ok(pictures) => pictures,
            Err(error) => return ArtifactAttempt::unmetered(Err(error)),
        };
        let mut progress = NoopProgress;
        let result = render(
            &illustration,
            meta.target_sentence(),
            learning,
            &mut progress,
            &accounting,
            mode,
        )
        .and_then(|(filename, cached)| {
            let path = illustration.filepath(filename.as_str())?;
            Ok((filename, path, cached))
        });
        if let Err(error) = soft::settle(&cache).map_err(StateFailure::new) {
            return failed_visual(error.into(), artifact, &scene_costs, &picture_costs);
        }
        let (result, refused) = match result {
            Err(error @ VisualFailure::NotSent) => (Err(error.into_error()), false),
            Err(VisualFailure::Refused { stage }) => {
                let spent = match artifact {
                    Artifact::Scene => draft.artifacts().scene().tally().done(),
                    _ => draft.artifacts().picture().tally().done(),
                };
                if gentle
                    && let Err(error) = soft::refuse(&cache, stage, scene_attempt, mode, spent)
                        .map_err(StateFailure::new)
                {
                    return failed_visual(error.into(), artifact, &scene_costs, &picture_costs);
                }
                if pass.salvage && stage != crate::models::GenerationStage::Picture {
                    match illustration.salvage() {
                        Ok(Some(filename)) => {
                            let result = illustration.filepath(&filename).and_then(|path| {
                                soft::settle(&cache).map_err(StateFailure::new)?;
                                Ok((filename, path, false))
                            });
                            (result, false)
                        }
                        Ok(None) => (Err(anyhow!("moderation refused at {stage:?}")), true),
                        Err(error) => (Err(error.into_error()), false),
                    }
                } else {
                    (Err(anyhow!("moderation refused at {stage:?}")), true)
                }
            }
            Err(VisualFailure::Failed(error)) => {
                if mode == SceneMode::Soft
                    && let Err(error) = soft::reject(&cache, pictures).map_err(StateFailure::new)
                {
                    return failed_visual(error.into(), artifact, &scene_costs, &picture_costs);
                }
                (Err(error), false)
            }
            Ok(value) => (Ok(value), false),
        };
        match result {
            Ok((filename, path, cached)) => {
                let (cost, related) =
                    match visual_costs(artifact, cached, &scene_costs, &picture_costs) {
                        Ok(costs) => costs,
                        Err(error) => return ArtifactAttempt::unmetered(Err(error)),
                    };
                attach_scene_cost(
                    ArtifactAttempt::new(Ok(artifact_file(filename, path, cached, cost)), cost),
                    artifact,
                    related,
                )
            }
            Err(error) => {
                let (cost, related) =
                    match visual_costs(artifact, false, &scene_costs, &picture_costs) {
                        Ok(costs) => costs,
                        Err(cost_error) => return ArtifactAttempt::unmetered(Err(cost_error)),
                    };
                let attempt =
                    attach_scene_cost(ArtifactAttempt::new(Err(error), cost), artifact, related);
                if refused {
                    attempt.with_fault(crate::session::AttemptFault::new(
                        "moderation",
                        "moderation refused",
                        None,
                        None,
                    ))
                } else {
                    attempt
                }
            }
        }
    }

    fn illustration(
        &self,
        draft: &CardDraft,
        cache: Cache,
        scene_costs: CostRecorder,
        picture_costs: CostRecorder,
        controls: RenderControls,
        accounting: AccountingHealth,
    ) -> Result<GeminiIllustration> {
        let meta = draft
            .meta()
            .ok_or_else(|| anyhow!("meta must be ready before illustration"))?;
        let learning = self.catalog.item(draft.pair().learning())?;
        let known = self.catalog.item(draft.pair().known())?;
        let client = self.access.client()?;
        let scene_client = MeteredGemini::new(client.clone(), scene_costs);
        let recall = GeminiRecall::new(
            client.clone(),
            RecallCard::new(
                ShownRecall::new(
                    known.prompt,
                    meta.source_sentence(),
                    meta.source_highlight(),
                    meta.source_hint(),
                ),
                HiddenRecall::from_profile(&learning, draft.term(), meta.target_sentence()),
            ),
            picture_costs.clone(),
        );
        let recall = PacedRecall::new(recall, self.state.pace);
        let picture_client = RequestCountingImage::guarded(
            MeteredGemini::new(client.clone(), picture_costs.clone()),
            cache.clone(),
            accounting,
        );
        let text = GeminiTextGate::new(
            &learning,
            self.cache.clone(),
            client,
            picture_costs,
            self.state.output,
        );
        let renderer =
            production_renderer(picture_client, recall, BorderDetector::new(6, 24, 240, 10))
                .with_text_judge(text)
                .with_look(self.access.client()?.look().clone());
        let renderer = renderer.with_attempt_archive(cache.filepath(IMAGE_ATTEMPTS_DIRECTORY)?);
        let renderer = if controls.salvage {
            renderer.with_salvage()
        } else {
            renderer
        };
        Ok(Illustration::new(
            cache.clone(),
            ReservedScene::new(
                SceneComposer::new(
                    scene_client,
                    learning.prompt.as_str(),
                    draft.term(),
                    controls.scene_attempt,
                )
                .with_mode(controls.mode),
                cache,
                controls.previous,
            ),
            renderer,
        ))
    }

    fn cell(&self, draft: &CardDraft) -> CardCell {
        CardCell::for_draft(self.cache.clone(), draft)
    }

    fn gentle(&self) -> bool {
        self.access
            .client()
            .is_ok_and(|client| client.look().gentle())
    }
}

/// Attach the archived verdict of one picture attempt that the provider judged.
///
/// A verdict belongs to this attempt when the archive grew, or when a typed
/// renderer rejection rewrote the same immutable sequence during resumed
/// review. Untyped failures keep the strict growth check, so a failure before
/// the provider never borrows an older rejected picture.
pub(super) fn judged(
    attempt: ArtifactAttempt<ArtifactFile>,
    cache: &Cache,
    archived: usize,
) -> ArtifactAttempt<ArtifactFile> {
    if attempt.error().is_none() {
        return attempt;
    }
    let rejected = attempt
        .error()
        .is_some_and(|error| error.downcast_ref::<MangaRenderRejection>().is_some());
    match latest_verdict(cache).filter(|verdict| {
        verdict.sequence() > archived || (rejected && verdict.sequence() == archived)
    }) {
        Some(verdict) => attempt.with_fault(verdict.fault()),
        None => attempt,
    }
}

/// Build the one-request renderer used by one outer artifact attempt.
pub(super) fn production_renderer<C, J>(
    client: C,
    recall: J,
    border: BorderDetector,
) -> MangaRenderer<J>
where
    C: ImageSource + 'static,
    J: RecallJudge,
{
    MangaRenderer::new(client, IMAGE_ATTEMPTS_PER_ARTIFACT, recall, border)
}

fn failed_visual(
    error: anyhow::Error,
    artifact: Artifact,
    scene: &CostRecorder,
    picture: &CostRecorder,
) -> ArtifactAttempt<ArtifactFile> {
    match visual_costs(artifact, false, scene, picture) {
        Ok((cost, related)) => {
            attach_scene_cost(ArtifactAttempt::new(Err(error), cost), artifact, related)
        }
        Err(error) => ArtifactAttempt::unmetered(Err(error)),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn previous_scene_cannot_be_loaded_without_card_metadata() {
        let root = tempfile::TempDir::new().expect("cache tempdir");
        let draft = CardDraft::new(
            "luciole",
            "a firefly",
            crate::session::LanguagePair::new("fr", "en"),
        );
        let production = VisualProduction::new(
            root.path().to_path_buf(),
            crate::languages::catalog(),
            GeminiAccess::unavailable(),
            CostAccounting::new(None),
            NativeOutput::Suppress,
        );
        let previous = production
            .cell(&draft)
            .cache()
            .previous_visual()
            .expect("previous revision");
        fs::write(
            previous.filepath(SCENE_FILE).expect("previous scene path"),
            include_bytes!("../../../tests/fixtures/production-scene.json"),
        )
        .expect("previous scene must persist");
        fs::write(
            previous
                .filepath(ILLUSTRATION_FILE)
                .expect("previous picture path"),
            b"previous picture",
        )
        .expect("previous picture must persist");
        assert!(
            production.scene(0, &draft).error().is_some(),
            "a previous visual made a scene ready before the draft had metadata"
        );
    }
}
