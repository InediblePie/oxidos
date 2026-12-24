//! Which process to end when memory runs out.

/// A volunteer holding fewer pages than this is passed over: ending it would free next to
/// nothing while something else grows.
pub const MIN_VOLUNTEER_PAGES: u64 = 4096; // 16 MiB

/// Pick from `(id, resident pages, volunteered)`: the largest process that offered to go first
/// (and is worth ending), else the largest of all.
pub fn victim(candidates: impl Iterator<Item = (u64, u64, bool)>) -> Option<u64> {
    candidates
        .max_by_key(|&(_, pages, volunteered)| (volunteered && pages >= MIN_VOLUNTEER_PAGES, pages))
        .map(|c| c.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(c: &[(u64, u64, bool)]) -> Option<u64> {
        victim(c.iter().copied())
    }

    #[test]
    fn the_largest_goes() {
        assert_eq!(pick(&[]), None);
        assert_eq!(pick(&[(2, 10, false), (3, 90_000, false), (4, 20, false)]), Some(3));
    }

    #[test]
    fn a_volunteer_goes_before_something_larger() {
        assert_eq!(pick(&[(2, 90_000, false), (3, 5_000, true), (4, 8_000, true)]), Some(4));
    }

    #[test]
    fn a_tiny_volunteer_is_passed_over() {
        assert_eq!(pick(&[(2, 90_000, false), (3, MIN_VOLUNTEER_PAGES - 1, true)]), Some(2));
        assert_eq!(pick(&[(2, 90_000, false), (3, MIN_VOLUNTEER_PAGES, true)]), Some(3));
    }
}
