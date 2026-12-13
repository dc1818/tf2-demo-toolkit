//! R05 offline prototype. This module is deliberately outside the live recorder.
//! One controller per in-flight clip, created after the scheduler latches stop.
//! Persist the stop intent, phase and returned state before applying any effect.
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Launch,
    Seek,
    Capture,
    Flush,
    Transfer,
    Verified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Cancelled,
    Draining {
        interrupted: bool,
        deadline: Duration,
    },
    CheckingTransfer,
    Recoverable,
    Verified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    CancelPendingWork,
    RequestGracefulEnd,
    PreserveForRecovery,
    FinishAndVerifyTransfer,
    RetainVerified,
}

/// Events must be routed by session + clip identity. A file appearing on disk,
/// the end command and a process exit are never sufficient verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    StopAgain,
    CaptureStarted,
    WriterClosed,
    ArtifactAndIdentityVerified,
    Failure,
    Poll,
}

impl State {
    /// Times are monotonic offsets from the same session clock.
    #[must_use]
    pub fn request(phase: Phase, now: Duration, grace: Duration) -> (Self, Effect) {
        match phase {
            Phase::Launch | Phase::Seek => (Self::Cancelled, Effect::CancelPendingWork),
            Phase::Capture | Phase::Flush => Self::drain(phase == Phase::Capture, now, grace),
            Phase::Transfer => (Self::CheckingTransfer, Effect::FinishAndVerifyTransfer),
            Phase::Verified => (Self::Verified, Effect::None),
        }
    }

    fn drain(interrupted: bool, now: Duration, grace: Duration) -> (Self, Effect) {
        (
            Self::Draining {
                interrupted,
                deadline: now.saturating_add(grace),
            },
            if interrupted {
                Effect::RequestGracefulEnd
            } else {
                Effect::None
            },
        )
    }

    #[must_use]
    pub fn next(self, event: Event, now: Duration, grace: Duration) -> (Self, Effect) {
        use Effect::*;
        use Event::*;
        use State::*;
        match (self, event) {
            // Launch/seek cancellation raced a start marker. End once, even if
            // more copies of the same marker arrive.
            (Cancelled, CaptureStarted) => Self::drain(true, now, grace),
            (Verified | Recoverable, _) => (self, None),
            (_, Failure) => (Recoverable, PreserveForRecovery),
            (Draining { deadline, .. }, _) if now >= deadline => (Recoverable, PreserveForRecovery),
            (
                Draining {
                    interrupted: true, ..
                },
                WriterClosed,
            ) => (Recoverable, PreserveForRecovery),
            (
                Draining {
                    interrupted: false, ..
                },
                WriterClosed,
            ) => (CheckingTransfer, FinishAndVerifyTransfer),
            (CheckingTransfer, ArtifactAndIdentityVerified) => (Verified, RetainVerified),
            _ => (self, None),
        }
    }
}

/// Check the base key too. TF2 and Director may react to a key without
/// considering the Alt modifier. The caller must supply resolved active binds.
pub fn alt_end_available(active_keys: &[&str], os_registration_succeeded: bool) -> bool {
    os_registration_succeeded
        && !active_keys.iter().any(|key| {
            matches!(
                key.trim().to_ascii_uppercase().as_str(),
                "END" | "ALT" | "LALT" | "RALT" | "ALT+END"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{Effect::*, Event::*, Phase, State::*, *};
    const START: Duration = Duration::from_secs(10);
    const GRACE: Duration = Duration::from_secs(30);
    const DUE: Duration = Duration::from_secs(40);

    #[test]
    fn cancel_before_capture_and_cover_late_start() {
        for phase in [Phase::Launch, Phase::Seek] {
            let (state, action) = State::request(phase, START, GRACE);
            assert_eq!((state, action), (Cancelled, CancelPendingWork));
            assert_eq!(state.next(StopAgain, START, GRACE), (Cancelled, None));
            let (late, action) = state.next(CaptureStarted, START, GRACE);
            assert_eq!(action, RequestGracefulEnd);
            assert_eq!(late.next(CaptureStarted, START, GRACE), (late, None));
            assert_eq!(
                late.next(WriterClosed, START, GRACE),
                (Recoverable, PreserveForRecovery)
            );
        }
    }

    #[test]
    fn interrupted_clip_cannot_be_promoted_by_valid_looking_media() {
        let (s, action) = State::request(Phase::Capture, START, GRACE);
        assert_eq!(action, RequestGracefulEnd);
        assert_eq!(s.next(ArtifactAndIdentityVerified, START, GRACE), (s, None));
        let (s, action) = s.next(WriterClosed, START, GRACE);
        assert_eq!((s, action), (Recoverable, PreserveForRecovery));
        assert_eq!(
            s.next(ArtifactAndIdentityVerified, START, GRACE),
            (Recoverable, None)
        );
    }

    #[test]
    fn repeated_stop_does_not_extend_deadline_or_end_twice() {
        for phase in [Phase::Capture, Phase::Flush] {
            let (s, _) = State::request(phase, START, GRACE);
            assert_eq!(
                s.next(StopAgain, DUE - Duration::from_secs(1), GRACE),
                (s, None)
            );
            for event in [Poll, WriterClosed, StopAgain] {
                assert_eq!(
                    s.next(event, DUE, GRACE),
                    (Recoverable, PreserveForRecovery)
                );
            }
        }
    }

    #[test]
    fn natural_flush_and_transfer_keep_only_verified_clips() {
        let (flush, action) = State::request(Phase::Flush, START, GRACE);
        assert_eq!(action, None);
        assert_eq!(
            flush.next(ArtifactAndIdentityVerified, START, GRACE),
            (flush, None)
        );
        let transfer = State::request(Phase::Transfer, START, GRACE);
        assert_eq!(flush.next(WriterClosed, START, GRACE), transfer);
        assert_eq!(transfer, (CheckingTransfer, FinishAndVerifyTransfer));
        assert_eq!(
            CheckingTransfer.next(StopAgain, DUE, GRACE),
            (CheckingTransfer, None)
        );
        assert_eq!(
            CheckingTransfer.next(ArtifactAndIdentityVerified, DUE, GRACE),
            (Verified, RetainVerified)
        );
        assert_eq!(
            State::request(Phase::Verified, START, GRACE),
            (Verified, None)
        );
        assert_eq!(Verified.next(Failure, DUE, GRACE), (Verified, None));
    }

    #[test]
    fn failures_preserve_work_and_cannot_be_replayed_into_success() {
        for phase in [
            Phase::Launch,
            Phase::Seek,
            Phase::Capture,
            Phase::Flush,
            Phase::Transfer,
        ] {
            let s = State::request(phase, START, GRACE).0;
            let (s, action) = s.next(Failure, START, GRACE);
            assert_eq!((s, action), (Recoverable, PreserveForRecovery));
            assert_eq!(s.next(StopAgain, DUE, GRACE), (Recoverable, None));
            assert_eq!(
                s.next(ArtifactAndIdentityVerified, DUE, GRACE),
                (Recoverable, None)
            );
        }
    }

    #[test]
    fn proposed_chord_rejects_active_bindings_and_registration_failure() {
        let defaults = include_str!("models.rs")
            .split("impl Default for MirvShortcuts {")
            .nth(1)
            .unwrap()
            .split("impl MirvShortcuts {")
            .next()
            .unwrap();
        let keys: Vec<_> = defaults
            .lines()
            .filter_map(|line| line.split('"').nth(1))
            .collect();
        assert!(keys.contains(&"F11") && keys.contains(&"0"));
        assert!(alt_end_available(&keys, true));
        assert!(!alt_end_available(&keys, false));
        for key in [" end ", "ALT", "Alt+End", "ralt", "LALT"] {
            assert!(!alt_end_available(&[key], true));
        }
    }
}
