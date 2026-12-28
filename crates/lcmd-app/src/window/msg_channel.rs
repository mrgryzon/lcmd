//! The channel that carries `Msg`s from worker threads to the window.
//!
//! The receiving side sleeps until a message arrives: every send also puts a
//! token into a one-slot wake-up channel that a main-loop future awaits. (A
//! timer polling the queue woke an idle application about 66 times a second.)

use std::sync::mpsc::{self, Receiver, SendError};

use lcmd_core::Msg;

/// The sending half: clonable, usable from any thread.
#[derive(Clone)]
pub struct MsgSender {
    messages: mpsc::Sender<Msg>,
    wake: async_channel::Sender<()>,
}

impl MsgSender {
    /// Queues `message` and wakes the receiving main loop.
    ///
    /// # Errors
    /// Returns the message when the receiver is gone.
    pub fn send(&self, message: Msg) -> Result<(), SendError<Msg>> {
        self.messages.send(message)?;
        // The token goes after the message, so a receiver that drained the
        // queue before this send finds a token and drains again. A full slot
        // means a wake-up is already pending.
        let _ = self.wake.try_send(());
        Ok(())
    }
}

/// The receiving half: the queue and the wake-up tokens.
pub struct MsgReceiver {
    pub messages: Receiver<Msg>,
    pub wake: async_channel::Receiver<()>,
}

#[must_use]
pub fn channel() -> (MsgSender, MsgReceiver) {
    let (messages_tx, messages) = mpsc::channel();
    let (wake_tx, wake) = async_channel::bounded(1);
    (
        MsgSender {
            messages: messages_tx,
            wake: wake_tx,
        },
        MsgReceiver { messages, wake },
    )
}
