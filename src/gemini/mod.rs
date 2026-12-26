//! Direct REST client for Gemini text, image, and TTS generation.

mod access;
mod client;
mod codec;
mod cost;
mod profile;
mod prompts;
mod protocol;
mod scene;
mod understanding;
mod workflow;

pub(crate) use access::GeminiAccess;
pub use client::{CredentialProbeError, GeminiClient, HttpTransport, Transport, TransportResponse};
pub use profile::{EmbeddedPrompts, GeminiProfile, GenerationStage, PromptPolicy, StageModels};
pub(crate) use protocol::UnusableReply;
pub use protocol::{GeminiApiError, RejectedReply};
pub(crate) use scene::{decode_composer, validate_cached as validate_cached_scene};
pub(crate) use understanding::GeminiUnderstanding;
pub(crate) use workflow::paced;
pub use workflow::workflow;

use anyhow::Result;

use crate::application::{
    BulkCorrection, CardCorrection, CardMetaGeneration, LearningTarget, Understanding,
};
use crate::generation::Speaker;
use crate::generation::{SceneMode, SceneSource, VisualResult};
use crate::session::{
    CardDraft, CardMeta, CardRevision, LanguagePair, RawInputBatch, SenseCorrection,
    SentenceLabelSelection, Understood, WordCandidate,
};

/// Return whether one error means Gemini rejected the configured API key.
#[must_use]
pub fn rejects_key(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CredentialProbeError>()
        .map(CredentialProbeError::rejects_key)
        .or_else(|| {
            error
                .downcast_ref::<GeminiApiError>()
                .map(GeminiApiError::rejects_key)
        })
        .unwrap_or(false)
}

impl<T> SceneSource for GeminiClient<T>
where
    T: Transport,
{
    /// Return one translated scene JSON document.
    fn scene(
        &self,
        language: &str,
        term: &str,
        sentence: &str,
        target: &str,
        attempt: u8,
        mode: SceneMode,
    ) -> VisualResult<serde_json::Value> {
        GeminiClient::<T>::scene_observed(
            self,
            language,
            term,
            sentence,
            target,
            (attempt, mode),
            |_| Ok(()),
        )
    }
}

impl<T> Speaker for GeminiClient<T>
where
    T: Transport,
{
    /// Return one PCM audio payload for the prompt and source text.
    fn speech(&self, prompt: &str, text: &str) -> Result<Vec<u8>> {
        GeminiClient::<T>::speech(self, prompt, text)
    }
}

impl<T> Understanding for GeminiClient<T>
where
    T: Transport,
{
    /// Return one reviewed candidate list from the raw user blob.
    fn understand(
        &self,
        raw: &RawInputBatch,
        known: &str,
        target: &LearningTarget,
    ) -> Result<Understood> {
        GeminiClient::<T>::understand(self, raw, known, target)
    }
}

impl<T> BulkCorrection for GeminiClient<T>
where
    T: Transport,
{
    /// Return the candidate list after one bulk user correction.
    fn correct_bulk(
        &self,
        candidate: &WordCandidate,
        comment: &str,
        pair: &LanguagePair,
    ) -> Result<SenseCorrection> {
        GeminiClient::<T>::correct_bulk(self, candidate, comment, pair)
    }
}

impl<T> CardMetaGeneration for GeminiClient<T>
where
    T: Transport,
{
    /// Return one rich card meta for a term plus the understanding context.
    fn generate_card_meta(
        &self,
        term: &str,
        understanding: &str,
        pair: &LanguagePair,
        request: Option<&SentenceLabelSelection>,
    ) -> Result<CardMeta> {
        GeminiClient::<T>::generate_card_meta(self, term, understanding, pair, request)
    }
}

impl<T> CardCorrection for GeminiClient<T>
where
    T: Transport,
{
    /// Return one card revision after a per-card user correction.
    fn correct_card(
        &self,
        draft: &CardDraft,
        comment: &str,
        pair: &LanguagePair,
    ) -> Result<CardRevision> {
        GeminiClient::<T>::correct_card(self, draft, comment, pair)
    }
}
