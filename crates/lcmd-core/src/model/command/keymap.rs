use crate::command::{Accelerator, InputContext};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const CTRL: Self = Self(1);
    pub const ALT: Self = Self(2);
    pub const SHIFT: Self = Self(4);
    pub const SUPER: Self = Self(8);

    pub const fn contains(self, modifier: Self) -> bool {
        self.0 & modifier.0 != 0
    }

    pub(crate) fn insert(&mut self, modifier: Self) {
        self.0 |= modifier.0;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub context: InputContext,
    pub accelerator: Accelerator,
    pub command: String,
}
