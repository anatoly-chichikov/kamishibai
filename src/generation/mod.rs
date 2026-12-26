//! Asset generation pipeline and its runtime contracts.

pub mod artifact_cache;
mod card_production;
mod catalog;
mod contracts;
pub(crate) mod layout;
pub(crate) mod lettering;
pub(crate) mod page_plan;
pub mod prompts;
pub mod speech;
pub(crate) mod storyboard;

pub mod manga;

pub use artifact_cache::Cache;
pub use card_production::restart_picture_request_series;
pub(crate) use card_production::{GeminiCardProduction, invalidate_draft};
#[cfg(test)]
pub(crate) use card_production::{invalidate_card, reserve_picture_request};
pub use catalog::SceneComposer;
pub(crate) use contracts::last_scene_attempt;
pub use contracts::{SceneMode, SceneSource, VisualFailure, VisualResult};
pub use prompts::{audio_prompt, manga_template, render_audio_prompt, visual_revision};
pub use speech::{Audio, Speaker};
