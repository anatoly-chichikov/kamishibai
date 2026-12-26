//! Which steps of one card run at the same time.

/// Decides which independent steps of one card wait for each other.
///
/// Nothing overlaps until an application chooses it, and it chooses each overlap on its own.
/// Requests, texts, verdicts, attempts, and the order in which steps are reported are the
/// same at any pace. Only time differs, and in the cases named below spending.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pace {
    media: bool,
    checks: bool,
}

impl Pace {
    /// Send one request at a time, each step after the one before it.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn in_turn() -> Self {
        Self {
            media: false,
            checks: false,
        }
    }

    /// Start the voice and the scene of a new card while its explanation is being written.
    ///
    /// Both start as soon as the sentence and transcription are settled, so the text step
    /// ends with the slowest of the three and has up to three requests open at once.
    ///
    /// A text step that fails after the early start has paid for one voice and one scene of a
    /// sentence that is thrown away; its retries go in turn, so this happens once per card.
    ///
    /// Early results wait for their turn in the workflow that bought them and in its clones,
    /// so keep one workflow per job. Another workflow finds the finished files in the cache
    /// and buys an early failure again.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn with_early_media(self) -> Self {
        Self {
            media: true,
            ..self
        }
    }

    /// Ask for the three checks of a drawn picture at once.
    ///
    /// A picture its first check turns away has paid for the other two as well.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn with_concurrent_checks(self) -> Self {
        Self {
            checks: true,
            ..self
        }
    }

    /// Tell whether the voice and the scene of a new card start before its explanation is ready.
    #[must_use]
    pub(crate) fn starts_media_early(self) -> bool {
        self.media
    }

    /// Tell whether the three checks of a drawn picture are asked for at once.
    #[must_use]
    pub(crate) fn runs_checks_together(self) -> bool {
        self.checks
    }
}
