//! "Apply to all" of the question about a taken name.

use crate::jobs::Answer;

/// The answers to a taken name given for the rest of the job. An undo hands them
/// from one step to the next.
#[derive(Clone, Debug, Default)]
pub(crate) struct Remembered {
    /// To any taken name.
    any: Option<Answer>,
    /// To one taken by what cannot be replaced, where `any` says to replace.
    irreplaceable: Option<Answer>,
}

impl Remembered {
    pub(super) fn answer(&self, replaceable: bool) -> Option<&Answer> {
        if replaceable {
            return self.any.as_ref();
        }
        let any = self.any.as_ref().filter(|answer| !replaces(answer));
        self.irreplaceable.as_ref().or(any)
    }

    pub(super) fn remember(&mut self, answer: &Answer, replaceable: bool) {
        if replaceable {
            self.any = Some(answer.clone());
        } else {
            self.irreplaceable = Some(answer.clone());
            self.any.get_or_insert_with(|| answer.clone());
        }
    }
}

/// Whether `answer` replaces what is there, or merges into it.
fn replaces(answer: &Answer) -> bool {
    matches!(
        answer,
        Answer::Overwrite
            | Answer::Retry
            | Answer::OverwriteOlder
            | Answer::OverwriteSmaller
            | Answer::OverwriteLarger
            | Answer::SkipSame
    )
}
