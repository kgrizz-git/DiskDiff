//! Ordering for the bounded saved-entry query.

use std::cmp::{Ordering, Reverse};

use crate::entry::Entry;

/// Position in the requested order; the greatest key is listed first, so
/// unknown values always end up last.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SortKey {
    Unknown,
    High(u64),
    Low(Reverse<u64>),
    Last(Vec<u8>),
    First(Reverse<Vec<u8>>),
}

impl SortKey {
    pub(crate) fn number(value: u64, known: bool, ascending: bool) -> Self {
        match (known, ascending) {
            (false, _) => SortKey::Unknown,
            (true, true) => SortKey::Low(Reverse(value)),
            (true, false) => SortKey::High(value),
        }
    }

    pub(crate) fn text(value: Vec<u8>, ascending: bool) -> Self {
        if ascending {
            SortKey::First(Reverse(value))
        } else {
            SortKey::Last(value)
        }
    }
}

pub(crate) struct Ranked {
    pub(crate) key: SortKey,
    pub(crate) path: Vec<u8>,
    pub(crate) entry: Entry,
    pub(crate) folder_size: u8,
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.path == other.path
    }
}

impl Eq for Ranked {}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key
            .cmp(&other.key)
            .then_with(|| other.path.cmp(&self.path))
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_sort_values_rank_last_in_both_directions() {
        for ascending in [false, true] {
            let unknown = SortKey::number(0, false, ascending);
            assert!(unknown < SortKey::number(0, true, ascending));
            assert!(unknown < SortKey::number(u64::MAX, true, ascending));
        }
    }
}
