//! Lets the voice and the scene of a new card start early and keeps them until their turn.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;

use crate::gemini::{RejectedReply, UnusableReply};
use crate::models::Pace;
use crate::session::{
    Artifact, ArtifactAttempt, ArtifactFile, AttemptFault, CardCell, CardDraft, StateFailure,
};

/// Decides which cards start their media early and hands each early result out in its turn.
#[derive(Clone)]
pub(super) struct Ahead {
    cache: PathBuf,
    pace: Pace,
    slots: Arc<Mutex<BTreeMap<usize, Early>>>,
}

impl Ahead {
    /// Keep early results for the cards under one cache root, starting nothing early.
    #[must_use]
    pub(super) fn new(cache: PathBuf) -> Self {
        Self {
            cache,
            pace: Pace::in_turn(),
            slots: Arc::default(),
        }
    }

    /// Choose whether anything may start early at all.
    #[must_use]
    pub(super) fn with_pace(self, pace: Pace) -> Self {
        Self { pace, ..self }
    }

    /// Tell whether nothing has been spent yet on the voice and the scene of this card.
    ///
    /// Spend charged by an earlier early start turns the next one down, so a text step that
    /// keeps failing pays for media it cannot use only once.
    #[must_use]
    pub(super) fn allows(&self, draft: &CardDraft) -> bool {
        let artifacts = draft.artifacts();
        self.pace.starts_media_early()
            && [artifacts.sound(), artifacts.scene()]
                .iter()
                .all(|slot| !slot.complete() && slot.cost().is_none() && slot.tally().done() == 0)
    }

    /// Drop whatever still waits in one slot, because its text is about to change.
    pub(super) fn forget(&self, slot: usize) {
        self.slots().remove(&slot);
    }

    /// Charge early spend to the text step that started it and keep its results for their turn.
    ///
    /// The results of a failed text step are dropped with its sentence. A result that could
    /// not be stored or accounted fails the text step, so the caller hears of it at once.
    #[must_use]
    pub(super) fn settle<T>(
        &self,
        slot: usize,
        draft: &CardDraft,
        text: ArtifactAttempt<T>,
        voice: ArtifactAttempt<ArtifactFile>,
        scene: ArtifactAttempt<ArtifactFile>,
    ) -> ArtifactAttempt<T> {
        let (voice, text) = charged(text, Artifact::Sound, voice);
        let (scene, text) = charged(text, Artifact::Scene, scene);
        if text.error().is_none()
            && let Some(subject) = Subject::of(&self.cache, draft)
        {
            self.slots().insert(
                slot,
                Early {
                    subject,
                    voice,
                    scene,
                },
            );
        }
        text
    }

    /// Hand out one early result, once and only for the sentence it was bought for.
    #[must_use]
    pub(super) fn take(
        &self,
        slot: usize,
        draft: &CardDraft,
        artifact: Artifact,
    ) -> Option<ArtifactAttempt<ArtifactFile>> {
        let subject = Subject::of(&self.cache, draft)?;
        let mut slots = self.slots();
        let early = slots
            .get_mut(&slot)
            .filter(|early| early.subject == subject)?;
        match artifact {
            Artifact::Sound => early.voice.take(),
            Artifact::Scene => early.scene.take(),
            Artifact::Meta | Artifact::Picture => None,
        }
        .and_then(Kept::attempt)
    }

    fn slots(&self) -> MutexGuard<'_, BTreeMap<usize, Early>> {
        self.slots
            .lock()
            .expect("invariant: early results must only be moved while their lock is held")
    }
}

/// The card and the sentence early results belong to.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Subject {
    cell: PathBuf,
    sentence: String,
}

impl Subject {
    /// Name the sentence of a draft, or nothing before its text is ready.
    fn of(root: &Path, draft: &CardDraft) -> Option<Self> {
        draft.meta().map(|meta| Self {
            cell: CardCell::for_draft(root, draft).cache().path(),
            sentence: String::from(meta.target_sentence()),
        })
    }
}

/// The early results of one card that nobody has asked for yet.
struct Early {
    subject: Subject,
    voice: Option<Kept>,
    scene: Option<Kept>,
}

/// One early result whose spend is already charged.
struct Kept {
    result: Result<ArtifactFile>,
    fault: Option<AttemptFault>,
}

impl Kept {
    /// Return the attempt as its own step would have, unless its file has disappeared since.
    fn attempt(self) -> Option<ArtifactAttempt<ArtifactFile>> {
        if self
            .result
            .as_ref()
            .is_ok_and(|file| !file.path().is_file())
        {
            return None;
        }
        let attempt = ArtifactAttempt::unmetered(self.result);
        Some(match self.fault {
            Some(fault) => attempt.with_fault(fault),
            None => attempt,
        })
    }
}

/// Move the spend of one early result onto the text step and decide whether to keep the rest.
///
/// A file and a failure caused by the model's answer are kept: a refusal leaves its fault, the
/// error itself says when an answer to the scene could not be read or used, and a paid voice
/// request has always been answered. A request nobody answered is forgotten and asked again in
/// its turn, so a pause never costs an attempt.
fn charged<T>(
    text: ArtifactAttempt<T>,
    artifact: Artifact,
    early: ArtifactAttempt<ArtifactFile>,
) -> (Option<Kept>, ArtifactAttempt<T>) {
    let (result, cost, related, fault) = early.into_accounted_parts();
    let text = cost
        .map(|cost| (artifact, cost))
        .into_iter()
        .chain(related)
        .fold(text, |text, (kind, cost)| {
            text.with_related_cost(kind, cost)
        });
    let answered = fault.is_some()
        || artifact == Artifact::Sound && cost.is_some()
        || result
            .as_ref()
            .is_err_and(|error| error.is::<RejectedReply>() || error.is::<UnusableReply>());
    match result {
        Err(error) if error.is::<StateFailure>() => (None, text.failed_with(error)),
        Err(_) if !answered => (None, text),
        result => (Some(Kept { result, fault }), text),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use anyhow::anyhow;
    use tempfile::{TempDir, tempdir};

    use super::*;
    use crate::session::{ArtifactSlot, CardArtifacts, CardMeta, GenerationCost, LanguagePair};

    fn folder() -> TempDir {
        tempdir().expect("early results must have a folder")
    }

    fn draft(sentence: &str) -> CardDraft {
        CardDraft::new("canard", "a duck", LanguagePair::new("FR", "EN")).with_meta(
            CardMeta::new(
                "ka.naʁ",
                "lə ka.naʁ naʒ",
                "duck",
                7,
                "The duck swims",
                "duck",
                "a water bird",
                "A bird near the pond",
                sentence,
            ),
            None,
        )
    }

    fn price(nanos: u64) -> Option<GenerationCost> {
        Some(GenerationCost::from_nanos(nanos))
    }

    fn made(root: &Path, name: &str, nanos: u64) -> ArtifactAttempt<ArtifactFile> {
        let path = root.join(name);
        fs::write(&path, b"made ahead").expect("an early file must be written");
        ArtifactAttempt::new(
            Ok(ArtifactFile::new(name, path, "10 B", false)),
            price(nanos),
        )
    }

    fn broken(cost: Option<GenerationCost>) -> ArtifactAttempt<ArtifactFile> {
        ArtifactAttempt::new(Err(anyhow!("the line went dead")), cost)
    }

    #[test]
    fn an_early_result_cannot_be_handed_out_twice() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let _ = ahead.settle(
            3,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            made(root.path(), "audio.wav", 73),
            made(root.path(), "scene.json", 391),
        );
        let handed = [
            Artifact::Sound,
            Artifact::Sound,
            Artifact::Scene,
            Artifact::Scene,
        ]
        .map(|artifact| ahead.take(3, &draft, artifact).is_some());
        assert_eq!(
            handed,
            [true, false, true, false],
            "one early voice or scene answered two steps, or none"
        );
    }

    #[test]
    fn an_early_result_cannot_serve_another_card_or_sentence() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let _ = ahead.settle(
            3,
            &draft("Le canard nage"),
            ArtifactAttempt::unmetered(Ok(())),
            made(root.path(), "audio.wav", 73),
            made(root.path(), "scene.json", 391),
        );
        let handed = [
            ahead.take(4, &draft("Le canard nage"), Artifact::Sound),
            ahead.take(3, &draft("Le canard dort"), Artifact::Sound),
        ]
        .map(|attempt| attempt.is_some());
        assert_eq!(
            handed,
            [false, false],
            "a voice made for one sentence was handed to another card or to a newer sentence"
        );
    }

    #[test]
    fn an_early_file_that_is_gone_cannot_be_handed_out() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let _ = ahead.settle(
            0,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            made(root.path(), "audio.wav", 73),
            made(root.path(), "scene.json", 391),
        );
        fs::remove_file(root.path().join("audio.wav")).expect("the early voice must be removable");
        assert!(
            ahead.take(0, &draft, Artifact::Sound).is_none(),
            "a card was given a voice that is no longer on disk"
        );
    }

    #[test]
    fn a_request_nobody_answered_cannot_wait_for_its_turn_as_a_failure() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let _ = ahead.settle(
            0,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            broken(None),
            broken(price(391)),
        );
        let handed = [Artifact::Sound, Artifact::Scene]
            .map(|artifact| ahead.take(0, &draft, artifact).is_some());
        assert_eq!(
            handed,
            [false, false],
            "a stop or a dead line ahead of its turn would cost the card an attempt"
        );
    }

    #[test]
    fn an_answer_nobody_could_use_cannot_be_forgotten_or_billed_again() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let _ = ahead.settle(
            0,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            broken(price(73)),
            broken(price(391)).with_fault(AttemptFault::new(
                "moderation",
                "moderation refused",
                None,
                None,
            )),
        );
        let handed = [Artifact::Sound, Artifact::Scene].map(|artifact| {
            ahead.take(0, &draft, artifact).map(|attempt| {
                let category = attempt.fault().map(|fault| fault.category().to_owned());
                (attempt.error().is_some(), category, attempt.into_parts().1)
            })
        });
        assert_eq!(
            handed,
            [
                Some((true, None, None)),
                Some((true, Some(String::from("moderation")), None)),
            ],
            "a paid refusal ahead of its turn lost its failure, its cause, or was billed twice"
        );
    }

    #[test]
    fn a_page_plan_nobody_could_read_cannot_be_forgotten() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let _ = ahead.settle(
            0,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            broken(None),
            ArtifactAttempt::new(
                Err(UnusableReply::new(anyhow!("the plan is not a plan")).into()),
                price(391),
            ),
        );
        assert!(
            ahead
                .take(0, &draft, Artifact::Scene)
                .is_some_and(|attempt| attempt.error().is_some()),
            "a plan that was paid for but could not be read left the card an extra attempt"
        );
    }

    #[test]
    fn an_answer_nobody_could_read_cannot_be_forgotten_with_its_archive() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let _ = ahead.settle(
            0,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            broken(None),
            ArtifactAttempt::new(
                Err(anyhow!("the plan is not a plan")
                    .context(RejectedReply::new("scene feature extractor", "a duck"))),
                price(391),
            ),
        );
        assert!(
            ahead
                .take(0, &draft, Artifact::Scene)
                .is_some_and(|attempt| attempt.error().is_some()),
            "a paid answer was asked for again because its archive could not be written"
        );
    }

    #[test]
    fn a_text_that_failed_cannot_lose_the_price_of_its_media_or_keep_them() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let text = ahead.settle::<()>(
            0,
            &draft,
            ArtifactAttempt::new(Err(anyhow!("no explanation")), price(19)),
            made(root.path(), "audio.wav", 73),
            made(root.path(), "scene.json", 391),
        );
        let (_, own, related, _) = text.into_accounted_parts();
        let kept = [Artifact::Sound, Artifact::Scene]
            .map(|artifact| ahead.take(0, &draft, artifact).is_some());
        assert_eq!(
            (own, related, kept),
            (
                price(19),
                vec![
                    (Artifact::Sound, GenerationCost::from_nanos(73)),
                    (Artifact::Scene, GenerationCost::from_nanos(391)),
                ],
                [false, false],
            ),
            "a failed text forgot what its media cost or left them for another sentence"
        );
    }

    #[test]
    fn a_storage_failure_ahead_cannot_pass_for_a_finished_text() {
        let root = folder();
        let ahead = Ahead::new(root.path().to_path_buf());
        let draft = draft("Le canard nage");
        let text = ahead.settle(
            0,
            &draft,
            ArtifactAttempt::unmetered(Ok(())),
            ArtifactAttempt::new(
                Err(StateFailure::new(anyhow!("the disk is full")).into()),
                price(73),
            ),
            made(root.path(), "scene.json", 391),
        );
        assert!(
            text.error().is_some_and(|error| error.is::<StateFailure>()),
            "a voice that could not be stored or billed let the text step end in success"
        );
    }

    #[test]
    fn a_card_that_already_paid_or_failed_cannot_start_early_again() {
        let ahead =
            Ahead::new(folder().path().to_path_buf()).with_pace(Pace::in_turn().with_early_media());
        let fresh = draft("Le canard nage");
        let with = |sound: ArtifactSlot, scene: ArtifactSlot| {
            let artifacts = fresh.artifacts();
            fresh.clone().with_artifacts(CardArtifacts::from_parts(
                artifacts.meta().clone(),
                scene,
                artifacts.picture().clone(),
                sound,
            ))
        };
        let [sound, scene] = [Artifact::Sound, Artifact::Scene].map(ArtifactSlot::fresh);
        let allowed = [
            fresh.clone(),
            with(
                sound.clone().accounted(GenerationCost::from_nanos(73)),
                scene.clone(),
            ),
            with(sound.clone(), scene.clone().attempted()),
            with(sound.discard(), scene),
        ]
        .map(|draft| ahead.allows(&draft));
        assert_eq!(
            allowed,
            [true, false, false, false],
            "a card with spent, failed, or discarded media could start new ones before its text"
        );
    }

    #[test]
    fn a_pace_without_early_media_cannot_start_anything_early() {
        let ahead = Ahead::new(folder().path().to_path_buf());
        let early = [
            ahead.clone(),
            ahead.with_pace(Pace::in_turn().with_concurrent_checks()),
        ]
        .map(|ahead| ahead.allows(&draft("Le canard nage")));
        assert_eq!(
            early,
            [false, false],
            "an application that did not choose early media had them started early"
        );
    }
}
