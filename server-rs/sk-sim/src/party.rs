//! Party rules the server applies the same on every screen (docs/design/coop-combat.md).

/// The effective party level where the engine reads the player's level (auto-calculated NPCs, leveled lists):
/// floor((max + mean) / 2) over the party members present (coop-combat.md 4b). None for an empty party.
pub fn effective_level(levels: &[u16]) -> Option<u16> {
    let max = *levels.iter().max()? as u64;
    let (n, sum) = (levels.len() as u64, levels.iter().map(|&l| l as u64).sum::<u64>());
    // (max + sum / n) / 2, floored, in integers: (max n + sum) / 2n
    Some(((max * n + sum) / (2 * n)) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_the_highest_and_the_average() {
        assert_eq!(effective_level(&[10, 4, 4]), Some(8), "max 10, mean 6");
        assert_eq!(effective_level(&[7]), Some(7), "a single player is their own level");
        assert_eq!(effective_level(&[5, 5, 5]), Some(5));
        assert_eq!(effective_level(&[1, 2]), Some(1), "max 2, mean 1.5: 1.75 floored");
        assert_eq!(effective_level(&[30, 1, 1, 1]), Some(19), "max 30, mean 8.25: 19.125");
        assert_eq!(effective_level(&[]), None);
    }
}
