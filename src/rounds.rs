//! Decides whether the player's kills won the round.
use crate::{clip::Event, util::SEC};

/// The round has to be won this soon after the last kill for that kill to have decided it. Leaves
/// time to finish a defuse, and for the win message to appear.
pub const DECIDES: i64 = 10 * SEC;
/// How far back earlier kills of the same round still belong to the clip.
pub const LOOKBACK: i64 = 30 * SEC;
/// A kill can be reported slightly after the win it caused.
const LATE: i64 = 2 * SEC;

#[derive(Default)]
pub struct Rounds {
    kills: Vec<(i64, Event)>,
    last_kill: Option<i64>,
    won: Option<i64>,
}

impl Rounds {
    /// Returns the kills, oldest first, once they turn out to have won the round.
    pub fn update(&mut self, ev: Event, t: i64) -> Option<Vec<(i64, Event)>> {
        match ev {
            Event::Kill | Event::Ace => {
                self.kills.push((t, ev));
                self.last_kill = Some(t);
            }
            // Whoever wins the round now, it was not this player's kill that saved it.
            Event::Death => self.last_kill = None,
            Event::RoundWon => self.won = Some(t),
            Event::RoundLost => *self = Rounds::default(),
            Event::Manual => {}
        }
        let (won, last) = (self.won?, self.last_kill);
        let decided = last.is_some_and(|k| won - k <= DECIDES && k - won <= LATE);
        let mut kills = std::mem::take(&mut self.kills);
        self.last_kill = None;
        if !decided {
            // Keep a kill that opens the next round.
            if t - won > LATE {
                self.won = None;
                if ev != Event::Death && let Some(k) = kills.pop() { self.kills = vec![k]; self.last_kill = last; }
            }
            return None;
        }
        self.won = None;
        kills.retain(|k| t - k.0 <= LOOKBACK);
        Some(kills)
    }

    /// How many kills belong to the current streak, and when it began. Each kill follows the one
    /// before it closely, as in a multikill.
    pub fn streak(&self, t: i64) -> (usize, i64) {
        let (mut n, mut from) = (0, t);
        for (k, _) in self.kills.iter().rev().filter(|k| k.1 == Event::Kill) {
            if from - k > DECIDES { break }
            (n, from) = (n + 1, *k);
        }
        (n, from)
    }

    /// True while a win message on screen would mean a clip.
    pub fn waiting(&self, t: i64) -> bool { self.last_kill.is_some_and(|k| t - k <= DECIDES) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Event::*;

    const NONE: [usize; 0] = [];

    /// Feeds events given in seconds; returns how many kills each saved clip has.
    fn run(events: &[(i64, Event)]) -> Vec<usize> {
        let mut r = Rounds::default();
        events.iter().filter_map(|(t, e)| r.update(*e, t * SEC)).map(|k| k.len()).collect()
    }

    #[test]
    fn winning_kills_are_clipped() {
        assert_eq!(run(&[(10, Kill), (15, Kill), (17, RoundWon)]), [2]);
        assert_eq!(run(&[(10, Kill), (19, RoundWon)]), [1]); // time to defuse
        assert_eq!(run(&[(10, RoundWon), (11, Kill)]), [1]); // reported late
    }

    #[test]
    fn other_kills_are_not() {
        assert_eq!(run(&[(10, Kill), (12, RoundLost)]), NONE);
        assert_eq!(run(&[(10, Kill), (30, RoundWon)]), NONE); // team won much later
        assert_eq!(run(&[(10, Kill), (12, Death), (14, RoundWon)]), NONE);
        assert_eq!(run(&[(10, RoundWon)]), NONE);
        assert_eq!(run(&[(10, Kill), (15, Kill)]), NONE);
    }

    #[test]
    fn rounds_do_not_mix() {
        assert_eq!(run(&[(10, Kill), (12, RoundLost), (20, Kill), (22, RoundWon)]), [1]);
        assert_eq!(run(&[(10, Kill), (12, RoundWon), (13, RoundWon), (25, Kill), (26, RoundWon)]), [1, 1]);
        assert_eq!(run(&[(10, RoundWon), (30, Kill), (32, RoundWon)]), [1]);
        assert_eq!(run(&[(10, RoundWon), (30, Kill)]), NONE);
        assert_eq!(run(&[(1, Kill), (45, Kill), (46, RoundWon)]), [1]); // beyond the lookback
    }

    #[test]
    fn streaks() {
        let mut r = Rounds::default();
        for t in [1, 20, 28, 35] { r.update(Kill, t * SEC); }
        assert_eq!(r.streak(35 * SEC), (3, 20 * SEC));
        assert_eq!(r.streak(60 * SEC).0, 0);
    }

    #[test]
    fn waits_only_after_a_kill() {
        let mut r = Rounds::default();
        assert!(!r.waiting(0));
        r.update(Kill, 5 * SEC);
        assert!(r.waiting(14 * SEC) && !r.waiting(16 * SEC));
        r.update(RoundWon, 14 * SEC);
        assert!(!r.waiting(14 * SEC));
    }
}
