use std::ops::Range;

/// 65,536 user IDs that belong to one box, as numbered by rootless Podman: 0 is the owner and
/// the subordinate IDs follow from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdRange {
    pub start: u32,
}

impl IdRange {
    pub const SIZE: u32 = 65_536;
    /// The `agent` user inside a box.
    const AGENT: u32 = 1000;

    /// The highest free range below `end`. The first `SIZE` IDs are left to containers outside
    /// agentbako.
    pub fn free(end: u32, used: &[Range<u32>]) -> Option<Self> {
        let count = end.saturating_sub(1) / Self::SIZE;
        (1..count)
            .rev()
            .map(|index| Self { start: 1 + index * Self::SIZE })
            .find(|ids| used.iter().all(|other| other.end <= ids.start || ids.end() <= other.start))
    }

    /// A box's folders record its range, which is how a kept workspace holds on to it. Any user
    /// inside the box may own them.
    pub fn of_folder_owner(owner: u32) -> Option<Self> {
        let index = owner.checked_sub(1)? / Self::SIZE;
        (index > 0).then_some(Self { start: 1 + index * Self::SIZE })
    }

    pub fn agent(self) -> u32 {
        self.start + Self::AGENT
    }

    pub fn end(self) -> u32 {
        self.start + Self::SIZE
    }

    pub fn as_range(self) -> Range<u32> {
        self.start..self.end()
    }

    /// A fixed SELinux category pair per range, so files keep their label across restarts.
    pub fn selinux_level(self) -> String {
        let index = self.start / Self::SIZE;
        format!("s0:c{},c{}", index % 512, 512 + index / 512 % 512)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u32 = IdRange::SIZE;

    #[test]
    fn ranges_are_handed_out_from_the_top_without_overlap() {
        let end = 1 + 4 * S;
        let first = IdRange::free(end, &[]).unwrap();
        assert_eq!(first.end(), end);
        let second = IdRange::free(end, &[first.as_range()]).unwrap();
        assert_eq!(second.end(), first.start);
    }

    #[test]
    fn a_partly_used_range_is_skipped() {
        let foreign = 1 + 3 * S + 10..1 + 3 * S + 20;
        assert_eq!(IdRange::free(1 + 4 * S, &[foreign]).unwrap().start, 1 + 2 * S);
    }

    #[test]
    fn the_first_range_is_never_handed_out() {
        assert_eq!(IdRange::free(1 + S, &[]), None);
    }

    #[test]
    fn a_folder_owner_leads_back_to_its_range() {
        let ids = IdRange { start: 1 + 7 * S };
        for owner in [ids.start, ids.agent(), ids.end() - 1] {
            assert_eq!(IdRange::of_folder_owner(owner), Some(ids));
        }
        assert_eq!(IdRange::of_folder_owner(0), None);
        assert_eq!(IdRange::of_folder_owner(1001), None);
    }
}
