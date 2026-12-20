//! Building matchups from a queue's searching tickets: each anchor, the longest-waiting ticket not
//! in a matchup yet, takes the tickets that keep the queue's rules with it, oldest first, until
//! the matchup is full, with one backtrack; then its teams are balanced by rating.

use std::time::Duration;

use laravel::str::Ulid;
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use crate::models::queue::{Queue, Shape};
use crate::models::rules::Kind;

/// A searching ticket, as the matcher read it.
pub(super) struct Candidate {
    pub id: Ulid,
    /// Its players and their ratings, in id order.
    pub players: Vec<(String, f64)>,
    /// The mean of its players' ratings.
    pub rating: f64,
    pub regions: Vec<String>,
    pub properties: Map<String, Value>,
    pub created_at: Timestamp,
}

impl Candidate {
    fn size(&self) -> u32 {
        self.players.len() as u32
    }

    /// Its players' ratings added up.
    fn total(&self) -> f64 {
        self.players.iter().map(|(_, rating)| rating).sum()
    }
}

/// A matchup the rules allow, by its tickets' places among the candidates.
pub(super) struct Found {
    /// Its tickets, the longest-waiting first.
    pub tickets: Vec<usize>,
    /// Each team's tickets, from team 1.
    pub teams: Vec<Vec<usize>>,
    /// The first region its tickets share, in the first of them with regions' order.
    pub region: Option<String>,
    /// Each `Equal` property's value and each `Overlap` property's shared elements.
    pub properties: Map<String, Value>,
}

/// The matchups `queue`'s rules allow among `candidates`, oldest first, at `now`: each ticket in
/// one at most.
// ponytail: each anchor scans the candidates after it, O(n²) in the 1,000 tickets a run reads;
// index the candidates by an Equal property if a queue's runs get slow.
pub(super) fn matchups(queue: &Queue, candidates: &[Candidate], now: Timestamp) -> Vec<Found> {
    let mut used = vec![false; candidates.len()];
    let mut found = Vec::new();
    for anchor in 0..candidates.len() {
        if used[anchor] {
            continue;
        }
        let after: Vec<usize> = (anchor + 1..candidates.len())
            .filter(|&i| !used[i])
            .collect();
        if let Some(matchup) = Rules::of(queue, candidates, anchor, now).fill(&after) {
            for &i in &matchup.tickets {
                used[i] = true;
            }
            found.push(matchup);
        }
    }
    found
}

/// What one anchor's matchup keeps: its rules as they apply after the anchor's wait.
struct Rules<'a> {
    shape: Shape,
    candidates: &'a [Candidate],
    anchor: usize,
    /// The rating window, unless the queue has none or it's optional now.
    window: Option<f64>,
    /// Each `Equal` property, and the anchor's value of it.
    equal: Vec<(&'a str, Option<&'a Value>)>,
    /// Each `Overlap` property.
    overlap: Vec<&'a str>,
}

/// A matchup being filled.
#[derive(Clone)]
struct Fill {
    tickets: Vec<usize>,
    players: u32,
    lowest: f64,
    highest: f64,
    /// Each `Overlap` property's elements every ticket has, in the anchor's order.
    overlaps: Vec<Vec<Value>>,
    /// The regions every ticket with regions has; `None` while none has any.
    regions: Option<Vec<String>>,
}

impl<'a> Rules<'a> {
    fn of(queue: &'a Queue, candidates: &'a [Candidate], anchor: usize, now: Timestamp) -> Self {
        let first = &candidates[anchor];
        let waited = Duration::try_from(now.duration_since(first.created_at)).unwrap_or_default();
        let mut rules = Self {
            shape: queue.shape(),
            candidates,
            anchor,
            window: None,
            equal: Vec::new(),
            overlap: Vec::new(),
        };
        for rule in &queue.rules {
            if rule.optional_after().is_some_and(|after| waited >= after) {
                continue;
            }
            match &rule.0 {
                Kind::Rating(rating) => rules.window = Some(rating.window(waited)),
                Kind::Equal(equal) => rules
                    .equal
                    .push((&equal.property, first.properties.get(&equal.property))),
                Kind::Overlap(overlap) => rules.overlap.push(&overlap.property),
            }
        }
        rules
    }

    /// The most players a matchup has.
    const fn most(&self) -> u32 {
        match self.shape {
            Shape::Teams { count, size } => count * size,
            Shape::Players { max, .. } => max,
        }
    }

    /// Whether `fill` is a matchup: full, or in a free-for-all `min` players or more.
    fn done(&self, fill: &Fill) -> bool {
        match self.shape {
            Shape::Teams { .. } => fill.players == self.most(),
            Shape::Players { min, .. } => fill.players >= min,
        }
    }

    /// The anchor's matchup: the tickets of `after` added in order while the matchup keeps the
    /// rules and has room, and when that stalls short of a matchup, once more without the last
    /// ticket added, from the ticket after it.
    fn fill(&self, after: &[usize]) -> Option<Found> {
        let anchor = &self.candidates[self.anchor];
        let mut fill = Fill {
            tickets: vec![self.anchor],
            players: anchor.size(),
            lowest: anchor.rating,
            highest: anchor.rating,
            overlaps: self
                .overlap
                .iter()
                .map(|property| list(anchor, property).to_vec())
                .collect(),
            regions: (!anchor.regions.is_empty()).then(|| anchor.regions.clone()),
        };
        let mut before_last = None;
        let (mut next, mut backtracked) = (0, false);
        loop {
            while next < after.len() && fill.players < self.most() {
                if let Some(more) = self.with(&fill, after[next]) {
                    before_last = Some(std::mem::replace(&mut fill, more));
                }
                next += 1;
            }
            if self.done(&fill) {
                return Some(self.found(fill));
            }
            if backtracked {
                return None;
            }
            let before = before_last.take()?;
            let last = fill.tickets[fill.tickets.len() - 1];
            next = after
                .iter()
                .position(|&i| i == last)
                .map_or(after.len(), |i| i + 1);
            fill = before;
            backtracked = true;
        }
    }

    /// `fill` with the ticket `i`, if the matchup keeps the rules and has room for it.
    fn with(&self, fill: &Fill, i: usize) -> Option<Fill> {
        let ticket = &self.candidates[i];
        let players = fill.players + ticket.size();
        let (lowest, highest) = (
            fill.lowest.min(ticket.rating),
            fill.highest.max(ticket.rating),
        );
        if players > self.most()
            || self.window.is_some_and(|window| highest - lowest > window)
            || self
                .equal
                .iter()
                .any(|&(property, value)| ticket.properties.get(property) != value)
        {
            return None;
        }
        let mut overlaps = Vec::with_capacity(fill.overlaps.len());
        for (shared, property) in fill.overlaps.iter().zip(&self.overlap) {
            let theirs = list(ticket, property);
            let kept: Vec<Value> = shared
                .iter()
                .filter(|element| theirs.contains(element))
                .cloned()
                .collect();
            if kept.is_empty() {
                return None;
            }
            overlaps.push(kept);
        }
        let regions = match &fill.regions {
            _ if ticket.regions.is_empty() => fill.regions.clone(),
            None => Some(ticket.regions.clone()),
            Some(shared) => {
                let kept: Vec<String> = shared
                    .iter()
                    .filter(|region| ticket.regions.contains(region))
                    .cloned()
                    .collect();
                if kept.is_empty() {
                    return None;
                }
                Some(kept)
            }
        };
        let mut tickets = fill.tickets.clone();
        tickets.push(i);
        self.teams(&tickets)?;
        Some(Fill {
            tickets,
            players,
            lowest,
            highest,
            overlaps,
            regions,
        })
    }

    /// `tickets` in teams: in team play, largest party first, then highest rating, each to the
    /// team with the lowest total rating that has room for it (`None` when one has no room); in a
    /// free-for-all, a team per ticket.
    fn teams(&self, tickets: &[usize]) -> Option<Vec<Vec<usize>>> {
        let Shape::Teams { count, size } = self.shape else {
            return Some(tickets.iter().map(|&i| vec![i]).collect());
        };
        let ticket = |i: usize| &self.candidates[i];
        let mut order = tickets.to_vec();
        order.sort_by(|&a, &b| {
            (ticket(b).size().cmp(&ticket(a).size()))
                .then(ticket(b).rating.total_cmp(&ticket(a).rating))
        });
        // Each team's tickets, players and total rating.
        let mut teams = vec![(Vec::new(), 0, 0.0_f64); count as usize];
        for i in order {
            let team = teams
                .iter_mut()
                .filter(|(_, players, _)| players + ticket(i).size() <= size)
                .min_by(|(_, _, a), (_, _, b)| a.total_cmp(b))?;
            team.0.push(i);
            team.1 += ticket(i).size();
            team.2 += ticket(i).total();
        }
        Some(teams.into_iter().map(|(tickets, ..)| tickets).collect())
    }

    fn found(&self, fill: Fill) -> Found {
        let mut properties = Map::new();
        for &(property, value) in &self.equal {
            if let Some(value) = value {
                properties.insert(property.to_owned(), value.clone());
            }
        }
        for (property, shared) in self.overlap.iter().zip(fill.overlaps) {
            properties.insert((*property).to_owned(), Value::Array(shared));
        }
        Found {
            teams: self
                .teams(&fill.tickets)
                .expect("every ticket of a fill has a team"),
            tickets: fill.tickets,
            region: fill.regions.and_then(|regions| regions.into_iter().next()),
            properties,
        }
    }
}

/// `ticket`'s list `property`, for an `Overlap`: empty if it isn't one.
fn list<'a>(ticket: &'a Candidate, property: &str) -> &'a [Value] {
    ticket
        .properties
        .get(property)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
