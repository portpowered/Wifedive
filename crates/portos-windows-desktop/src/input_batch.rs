//! Track the prefix accepted by `SendInput` without having to inspect a
//! Win32 union. The tests use the same bookkeeping without sending input.

use std::io;

pub(crate) fn check_count(sent: usize, count: usize) -> io::Result<()> {
    if sent == count {
        Ok(())
    } else if sent == 0 {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "Windows blocked the input"))
    } else {
        Err(io::Error::other(format!("Windows accepted only {sent} of {count} input events")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypedKey {
    Virtual(u16, bool),
    Unicode(u16),
}

/// Keys left down by typing and chords, including unpaired Unicode packets.
/// Keep this state with the desktop until every release succeeds.
#[derive(Default)]
pub struct TypingState {
    pub(crate) down: Vec<TypedKey>,
}

impl TypingState {
    /// Each event pairs a key with its direction (true for down).
    pub(crate) fn submit(
        &mut self,
        events: &[(TypedKey, bool)],
        send: impl FnOnce(&[(TypedKey, bool)]) -> io::Result<usize>,
    ) -> io::Result<()> {
        let accepted = send(events)?;
        for &(key, down) in events.iter().take(accepted) {
            self.down.retain(|k| *k != key);
            if down {
                self.down.push(key);
            }
        }
        check_count(accepted, events.len())
    }

    /// A rejected key up must not prevent release of any other key.
    pub(crate) fn release_with(&mut self, mut send: impl FnMut(&[(TypedKey, bool)]) -> io::Result<usize>) -> io::Result<()> {
        let mut result = Ok(());
        for key in self.down.clone().into_iter().rev() {
            let released = self.submit(&[(key, false)], &mut send);
            result = result.and(released);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::TypedKey::{Unicode, Virtual};
    use super::{TypingState, io};

    #[test]
    fn a_partial_press_and_blocked_modifier_stay_pending_until_released() {
        let mut typing = TypingState::default();
        let ctrl = Virtual(0x11, false);
        let right = Virtual(0x27, true);
        typing.submit(&[(ctrl, true)], |_| Ok(1)).unwrap();
        let error = typing.submit(&[(right, true), (right, false)], |_| Ok(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(typing.down, [ctrl, right]);
        // Immediate cleanup can also be blocked. The owner still has both
        // keys to release when ending the session.
        assert!(typing.release_with(|_| Ok(0)).is_err());
        assert_eq!(typing.down, [ctrl, right]);
        let mut attempts = Vec::new();
        let result = typing.release_with(|events| {
            attempts.extend_from_slice(events);
            Ok(usize::from(events[0].0 != ctrl))
        });
        assert!(result.is_err());
        assert_eq!(attempts, [(right, false), (ctrl, false)]);
        assert_eq!(typing.down, [ctrl]);
        typing
            .release_with(|events| {
                assert_eq!(events, [(ctrl, false)]);
                Ok(1)
            })
            .unwrap();
        assert_eq!(typing.down, [] as [super::TypedKey; 0]);
    }

    #[test]
    fn a_unicode_batch_keeps_only_the_unpaired_unit() {
        let high = Unicode(0xd83d);
        let low = Unicode(0xde00);
        let packets = [(high, true), (high, false), (low, true), (low, false)];
        for (sent, expected) in [(0, None), (1, Some(high)), (2, None), (3, Some(low)), (4, None)] {
            let mut typing = TypingState::default();
            let result = typing.submit(&packets, |_| Ok(sent));
            assert_eq!(result.is_ok(), sent == 4);
            assert_eq!(typing.down, expected.as_slice());
            if sent == 0 {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            }
        }
    }
}
