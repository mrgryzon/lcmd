//! Flow control: how much of a data stream may still be sent. Each stream of
//! each request starts with [`INITIAL_CREDIT`]; the reader gives back what it
//! used with [`crate::Message::Credit`].

/// The credit of a new stream, in bytes.
pub const INITIAL_CREDIT: u32 = 1024 * 1024;
/// The reader gives credit back when this much was used.
pub const CREDIT_STEP: u32 = 512 * 1024;

/// The sender's side.
#[derive(Clone, Copy, Debug)]
pub struct SendCredit(u32);

impl Default for SendCredit {
    fn default() -> Self {
        Self(INITIAL_CREDIT)
    }
}

impl SendCredit {
    /// How many bytes may be sent now.
    pub fn available(self) -> usize {
        usize::try_from(self.0).unwrap_or(usize::MAX)
    }

    /// Uses `bytes`; `false` (and nothing used) when they are not covered.
    #[must_use]
    pub fn spend(&mut self, bytes: usize) -> bool {
        match u32::try_from(bytes)
            .ok()
            .and_then(|bytes| self.0.checked_sub(bytes))
        {
            Some(left) => {
                self.0 = left;
                true
            }
            None => false,
        }
    }

    /// Credit given back by the reader; `false` when it exceeds the maximum.
    #[must_use]
    pub fn add(&mut self, bytes: u32) -> bool {
        match self.0.checked_add(bytes) {
            Some(sum) => {
                self.0 = sum;
                true
            }
            None => false,
        }
    }
}

/// The reader's side.
#[derive(Clone, Copy, Debug)]
pub struct ReceiveCredit {
    /// What the sender may still send.
    open: u32,
    /// Used and not given back yet.
    used: u32,
}

impl Default for ReceiveCredit {
    fn default() -> Self {
        Self {
            open: INITIAL_CREDIT,
            used: 0,
        }
    }
}

impl ReceiveCredit {
    /// Counts `bytes` that arrived; `false` when the sender had no credit for
    /// them (a protocol error).
    #[must_use]
    pub fn receive(&mut self, bytes: usize) -> bool {
        match u32::try_from(bytes)
            .ok()
            .and_then(|bytes| self.open.checked_sub(bytes))
        {
            Some(left) => {
                self.open = left;
                true
            }
            None => false,
        }
    }

    /// Counts `bytes` as used up; the credit to give back now, if any.
    pub fn consume(&mut self, bytes: usize) -> Option<u32> {
        // Never more than arrived, so never more than the initial credit.
        self.used = self
            .used
            .saturating_add(u32::try_from(bytes).unwrap_or(u32::MAX));
        if self.used < CREDIT_STEP {
            return None;
        }
        let give = std::mem::take(&mut self.used);
        self.open = self.open.saturating_add(give);
        Some(give)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::MAX_DATA;

    #[test]
    fn a_stream_never_stalls_and_never_exceeds_the_window() {
        let mut send = SendCredit::default();
        let mut receive = ReceiveCredit::default();
        let mut queued = 0;
        for round in 0..1000 {
            let chunk = 1 + round * 7919 % MAX_DATA;
            while !send.spend(chunk) {
                // The sender waits: the reader uses up everything.
                assert!(queued > 0, "stalled in round {round}");
                if let Some(credit) = receive.consume(std::mem::take(&mut queued)) {
                    assert!(send.add(credit));
                }
            }
            assert!(receive.receive(chunk));
            queued += chunk;
            assert!(queued <= INITIAL_CREDIT as usize);
        }
    }

    #[test]
    fn too_much_is_refused() {
        let mut receive = ReceiveCredit::default();
        assert!(receive.receive(INITIAL_CREDIT as usize));
        assert!(!receive.receive(1));
        let mut send = SendCredit::default();
        assert!(!send.spend(INITIAL_CREDIT as usize + 1));
        assert!(!send.add(u32::MAX));
        assert_eq!(send.available(), INITIAL_CREDIT as usize);
    }
}
