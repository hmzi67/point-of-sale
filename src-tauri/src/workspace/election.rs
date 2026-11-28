//! Automatic Main Counter takeover: when the Main Counter goes quiet, the
//! other counters choose a new one among themselves over Wi-Fi, without
//! the internet. A simplified Raft election, as pure logic (no clock, no
//! network: `runtime` feeds it messages and the time, and carries out the
//! `Action`s), so every case is testable.
//!
//! - **Heartbeat.** The Main Counter says `Hub` every 2 s; every other
//!   counter says `Member` (that is how everyone knows who is on the network).
//! - **Election.** A counter that has not heard the Main Counter for 10 s
//!   (plus a per-counter delay, so two rarely start at once) asks for votes
//!   in the next term. It wins with a **majority of the counters seen on the
//!   network**, so two halves of a split network can never both have a Main
//!   Counter: only the half with the majority elects one.
//! - **Freshest data wins.** A counter only votes for one whose data is at
//!   least as recent as its own (the term of the hub it last synced with, then
//!   how far it read it), so the new Main Counter has the most.
//! - **No disruption.** A counter still hearing the Main Counter never votes,
//!   and neither does the Main Counter itself, so a counter whose Wi-Fi
//!   blipped cannot unseat a healthy one.
//! - **Lease.** A Main Counter that cannot see a majority any more (it is the
//!   one cut off) stops deciding stock (`has_quorum`): its counters record
//!   sales as offline sales until it is back with the majority.
//! - **Terms only grow.** A Main Counter that hears one with a higher term
//!   steps down and becomes an ordinary counter again.
//!
//! With fewer than 3 counters on the network there is no majority to lose
//! one and still elect, so nothing is taken over automatically.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// Milliseconds.
pub const BEAT_MS: u64 = 2_000;
pub const TIMEOUT_MS: u64 = 10_000;
/// Up to this much more, different for every counter and term.
pub const JITTER_MS: u64 = 4_000;
/// A counter seen this recently counts towards the majority.
pub const MEMBER_WINDOW_MS: u64 = 30 * 60 * 1000;
/// Counters needed on the network before anyone takes over automatically.
pub const MIN_MEMBERS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Msg {
    Hub { from: String, term: u64 },
    Member { from: String, term: u64 },
    Elect { from: String, term: u64, data_term: u64, cursor: i64 },
    Vote { from: String, term: u64, candidate: String },
}

impl Msg {
    fn from(&self) -> &str {
        match self {
            Msg::Hub { from, .. } | Msg::Member { from, .. } | Msg::Elect { from, .. } | Msg::Vote { from, .. } => from,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send(Msg),
    /// This counter won `term`: build the hub copy and serve.
    BecomeMain { term: u64 },
    /// `main` is the Main Counter of `term`: sync with it.
    Follow { main: String, term: u64 },
    /// Another Main Counter has a higher term: stop serving.
    StepDown { term: u64 },
    /// Store the term and vote (they must survive a restart).
    Persist { term: u64, voted_for: Option<String> },
}

#[derive(Debug, Clone)]
pub struct Node {
    pub me: String,
    pub term: u64,
    pub voted_for: Option<String>,
    /// The Main Counter as far as this counter knows (`None`: Wi-Fi sync off).
    pub main: Option<String>,
    /// How recent this counter's data is: the term of the hub it last synced
    /// with, and how far it read it.
    pub data_term: u64,
    pub cursor: i64,
    /// A desktop counter that is connected can be elected (a phone cannot
    /// serve the others).
    pub can_lead: bool,
    /// Most counters seen on the network lately (kept across restarts), so a
    /// restarted counter cannot forget how many make a majority.
    pub known_members: usize,
    last_hub_beat: u64,
    last_sent: u64,
    members: HashMap<String, u64>,
    votes: HashSet<String>,
    candidate_term: Option<u64>,
    election_at: u64,
}

impl Node {
    pub fn new(me: &str, term: u64, voted_for: Option<String>, main: Option<String>, now: u64) -> Self {
        let mut node = Node {
            me: me.to_string(),
            term,
            voted_for,
            main,
            data_term: 0,
            cursor: 0,
            can_lead: true,
            known_members: 0,
            last_hub_beat: now,
            last_sent: 0,
            members: HashMap::new(),
            votes: HashSet::new(),
            candidate_term: None,
            election_at: 0,
        };
        node.schedule(now);
        node
    }

    pub fn is_main(&self) -> bool {
        self.main.as_deref() == Some(self.me.as_str())
    }

    fn jitter(&self) -> u64 {
        let mut h: u64 = 1469598103934665603;
        for b in self.me.bytes().chain(self.term.to_le_bytes()) {
            h = (h ^ b as u64).wrapping_mul(1099511628211);
        }
        h % JITTER_MS
    }

    fn schedule(&mut self, now: u64) {
        self.election_at = now + TIMEOUT_MS + self.jitter();
    }

    fn seen(&mut self, who: &str, now: u64) {
        if who != self.me {
            self.members.insert(who.to_string(), now);
        }
    }

    /// Counters (this one included) seen within `window` ms.
    fn present(&self, now: u64, window: u64) -> usize {
        1 + self.members.values().filter(|t| now.saturating_sub(**t) <= window).count()
    }

    /// Counters that make up the network: seen in the last half hour, or the
    /// most remembered from before a restart.
    pub fn members(&self, now: u64) -> usize {
        self.present(now, MEMBER_WINDOW_MS).max(self.known_members)
    }

    fn majority(&self, now: u64) -> usize {
        self.members(now) / 2 + 1
    }

    fn hub_alive(&self, now: u64) -> bool {
        self.is_main() || now.saturating_sub(self.last_hub_beat) <= TIMEOUT_MS
    }

    /// The Main Counter may decide stock: it still sees a majority (or the
    /// network is too small for anyone else to take over).
    pub fn has_quorum(&self, now: u64) -> bool {
        let members = self.members(now);
        members < MIN_MEMBERS || self.present(now, TIMEOUT_MS) >= members / 2 + 1
    }

    /// This counter was made the Main Counter by hand (Settings): a new term.
    pub fn force_main(&mut self, now: u64) -> Vec<Action> {
        self.term += 1;
        self.voted_for = Some(self.me.clone());
        self.main = Some(self.me.clone());
        self.candidate_term = None;
        self.last_sent = now;
        vec![
            Action::Persist { term: self.term, voted_for: self.voted_for.clone() },
            Action::BecomeMain { term: self.term },
            Action::Send(Msg::Hub { from: self.me.clone(), term: self.term }),
        ]
    }

    fn adopt_term(&mut self, term: u64, out: &mut Vec<Action>) {
        if term > self.term {
            self.term = term;
            self.voted_for = None;
            self.candidate_term = None;
            out.push(Action::Persist { term, voted_for: None });
        }
    }

    pub fn tick(&mut self, now: u64) -> Vec<Action> {
        let mut out = Vec::new();
        if now.saturating_sub(self.last_sent) >= BEAT_MS {
            self.last_sent = now;
            out.push(Action::Send(if self.is_main() {
                Msg::Hub { from: self.me.clone(), term: self.term }
            } else {
                Msg::Member { from: self.me.clone(), term: self.term }
            }));
        }
        let wifi_sync_on = self.main.is_some();
        if !self.is_main() && wifi_sync_on && self.can_lead && !self.hub_alive(now) && now >= self.election_at {
            if self.members(now) < MIN_MEMBERS {
                self.schedule(now); // too few counters to take over safely
                return out;
            }
            self.term += 1;
            self.voted_for = Some(self.me.clone());
            self.votes = HashSet::from([self.me.clone()]);
            self.candidate_term = Some(self.term);
            self.schedule(now);
            out.push(Action::Persist { term: self.term, voted_for: self.voted_for.clone() });
            out.push(Action::Send(Msg::Elect { from: self.me.clone(), term: self.term, data_term: self.data_term, cursor: self.cursor }));
        }
        out
    }

    pub fn on_msg(&mut self, msg: &Msg, now: u64) -> Vec<Action> {
        let mut out = Vec::new();
        if msg.from() == self.me {
            return out;
        }
        self.seen(msg.from(), now);
        self.known_members = self.known_members.max(self.present(now, MEMBER_WINDOW_MS));
        match msg {
            Msg::Hub { from, term } => {
                if *term > self.term || (*term == self.term && self.main.as_deref() != Some(from)) || !self.is_main() && *term >= self.term {
                    let was_main = self.is_main();
                    self.adopt_term(*term, &mut out);
                    if *term >= self.term || !was_main {
                        if was_main && from != &self.me {
                            out.push(Action::StepDown { term: *term });
                        }
                        if self.main.as_deref() != Some(from) {
                            out.push(Action::Follow { main: from.clone(), term: *term });
                        }
                        self.main = Some(from.clone());
                        self.last_hub_beat = now;
                        self.candidate_term = None;
                    }
                } else if !self.is_main() && self.main.as_deref() == Some(from) {
                    // The Main Counter we follow, at a lower term than one we
                    // raised ourselves in an election nobody joined: it is
                    // alive, so it stays.
                    self.last_hub_beat = now;
                    self.candidate_term = None;
                }
                self.schedule(now);
            }
            Msg::Member { .. } => {}
            Msg::Elect { from, term, data_term, cursor } => {
                // Pre-vote: while the Main Counter is heard (or this is it),
                // nobody votes and nobody's term moves.
                if *term < self.term || self.hub_alive(now) {
                    return out;
                }
                // Without a Main Counter, terms move on even when the vote is
                // refused, so the freshest counter can stand in the next one.
                let grant = self.can_vote_for(from, *term, *data_term, *cursor);
                self.adopt_term(*term, &mut out);
                if !grant {
                    return out;
                }
                self.voted_for = Some(from.clone());
                self.schedule(now);
                out.push(Action::Persist { term: self.term, voted_for: self.voted_for.clone() });
                out.push(Action::Send(Msg::Vote { from: self.me.clone(), term: *term, candidate: from.clone() }));
            }
            Msg::Vote { from, term, candidate } => {
                if candidate == &self.me && self.candidate_term == Some(*term) && *term == self.term {
                    self.votes.insert(from.clone());
                    if self.votes.len() >= self.majority(now) {
                        self.candidate_term = None;
                        self.main = Some(self.me.clone());
                        self.last_sent = now;
                        out.push(Action::BecomeMain { term: self.term });
                        out.push(Action::Send(Msg::Hub { from: self.me.clone(), term: self.term }));
                    }
                }
            }
        }
        out
    }

    fn can_vote_for(&self, candidate: &str, term: u64, data_term: u64, cursor: i64) -> bool {
        let free = term > self.term || self.voted_for.is_none() || self.voted_for.as_deref() == Some(candidate);
        free && (data_term, cursor) >= (self.data_term, self.cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A network of nodes with a message bus that can drop links.
    struct Net {
        nodes: Vec<Node>,
        now: u64,
        /// cut[i][j]: messages from i do not reach j.
        cut: Vec<Vec<bool>>,
        down: Vec<bool>,
        log: Vec<String>,
    }

    impl Net {
        fn new(n: usize, main: usize) -> Net {
            let names: Vec<String> = (0..n).map(|i| format!("c{i}")).collect();
            let nodes = names.iter().map(|me| Node::new(me, 1, None, Some(names[main].clone()), 0)).collect();
            Net { nodes, now: 0, cut: vec![vec![false; n]; n], down: vec![false; n], log: Vec::new() }
        }

        fn deliver(&mut self, from: usize, actions: Vec<Action>) {
            let mut queue: Vec<(usize, Action)> = actions.into_iter().map(|a| (from, a)).collect();
            while let Some((from, action)) = queue.pop() {
                match action {
                    Action::Send(msg) => {
                        for to in 0..self.nodes.len() {
                            if to != from && !self.down[to] && !self.down[from] && !self.cut[from][to] {
                                let now = self.now;
                                for a in self.nodes[to].on_msg(&msg, now) {
                                    queue.push((to, a));
                                }
                            }
                        }
                    }
                    Action::BecomeMain { term } => self.log.push(format!("{} main t{term}", self.nodes[from].me)),
                    Action::StepDown { term } => self.log.push(format!("{} stepdown t{term}", self.nodes[from].me)),
                    Action::Follow { .. } | Action::Persist { .. } => {}
                }
            }
        }

        fn run(&mut self, ms: u64) {
            let end = self.now + ms;
            while self.now < end {
                self.now += 250;
                for i in 0..self.nodes.len() {
                    if !self.down[i] {
                        let now = self.now;
                        let actions = self.nodes[i].tick(now);
                        self.deliver(i, actions);
                    }
                }
            }
        }

        fn mains(&self) -> Vec<usize> {
            (0..self.nodes.len()).filter(|i| !self.down[*i] && self.nodes[*i].is_main()).collect()
        }

        fn split(&mut self, a: &[usize], b: &[usize]) {
            for &i in a {
                for &j in b {
                    self.cut[i][j] = true;
                    self.cut[j][i] = true;
                }
            }
        }
    }

    #[test]
    fn a_healthy_main_counter_stays_main() {
        let mut net = Net::new(3, 0);
        net.run(120_000);
        assert_eq!(net.mains(), vec![0]);
        assert!(net.log.is_empty(), "{:?}", net.log);
        assert!(net.nodes[0].has_quorum(net.now));
    }

    #[test]
    fn when_the_main_counter_dies_exactly_one_other_takes_over_and_everyone_follows_it() {
        let mut net = Net::new(3, 0);
        net.run(10_000);
        net.down[0] = true;
        net.run(30_000);
        let mains = net.mains();
        assert_eq!(mains.len(), 1, "{:?}", net.log);
        let new_main = net.nodes[mains[0]].me.clone();
        for i in 1..3 {
            assert_eq!(net.nodes[i].main.as_deref(), Some(new_main.as_str()));
        }
        assert!(net.nodes[mains[0]].term > 1);
    }

    #[test]
    fn the_counter_with_the_freshest_data_is_chosen() {
        let mut net = Net::new(4, 0);
        net.nodes[1].cursor = 90;
        net.nodes[2].cursor = 100; // read the most from the old Main Counter
        net.nodes[3].cursor = 80;
        net.run(10_000);
        net.down[0] = true;
        net.run(40_000);
        assert_eq!(net.mains(), vec![2], "{:?}", net.log);
    }

    #[test]
    fn the_old_main_counter_steps_down_when_it_comes_back() {
        let mut net = Net::new(3, 0);
        net.run(10_000);
        net.down[0] = true;
        net.run(30_000);
        let new_main = net.mains()[0];
        net.down[0] = false;
        net.run(10_000);
        assert_eq!(net.mains(), vec![new_main], "{:?}", net.log);
        assert_eq!(net.nodes[0].main, Some(net.nodes[new_main].me.clone()));
    }

    #[test]
    fn a_split_network_never_has_two_main_counters_and_the_cut_off_one_stops_deciding_stock() {
        let mut net = Net::new(5, 0);
        net.run(10_000);
        net.split(&[0, 1], &[2, 3, 4]);
        net.run(60_000);
        let mains = net.mains();
        let majority_main = mains.iter().copied().find(|m| *m >= 2);
        assert!(majority_main.is_some(), "the big half elects one: {:?}", net.log);
        // The old one still thinks it is Main, but without a majority it may
        // not decide stock — so there is never a second stock authority.
        if mains.contains(&0) {
            assert!(!net.nodes[0].has_quorum(net.now), "the cut-off Main Counter lost its lease");
        }
        assert!(net.nodes[majority_main.unwrap()].has_quorum(net.now));
        // Healed: one Main Counter, the newest.
        net.cut = vec![vec![false; 5]; 5];
        net.run(10_000);
        assert_eq!(net.mains(), vec![majority_main.unwrap()], "{:?}", net.log);
    }

    #[test]
    fn a_counter_whose_wifi_blipped_cannot_unseat_a_healthy_main_counter() {
        let mut net = Net::new(3, 0);
        net.run(10_000);
        net.split(&[2], &[0, 1]);
        net.run(30_000); // counter 2 times out and asks for votes nobody gives
        net.cut = vec![vec![false; 3]; 3];
        net.run(10_000);
        assert_eq!(net.mains(), vec![0], "{:?}", net.log);
        assert!(net.nodes.iter().all(|n| n.main.as_deref() == Some("c0")));
    }

    #[test]
    fn two_counters_alone_never_take_over() {
        let mut net = Net::new(2, 0);
        net.run(10_000);
        net.down[0] = true;
        net.run(60_000);
        assert!(net.mains().is_empty(), "too few to have a majority without the Main Counter");
    }

    #[test]
    fn a_restarted_counter_remembers_how_many_make_a_majority() {
        let mut node = Node::new("c1", 3, None, Some("c0".into()), 0);
        node.known_members = 5;
        assert_eq!(node.members(0), 5);
        assert_eq!(node.majority(0), 3);
    }

    #[test]
    fn making_a_counter_main_by_hand_raises_the_term_and_the_old_one_follows() {
        let mut net = Net::new(3, 0);
        net.run(10_000);
        let actions = net.nodes[1].force_main(net.now);
        net.deliver(1, actions);
        net.run(5_000);
        assert_eq!(net.mains(), vec![1], "{:?}", net.log);
        assert!(net.log.contains(&"c0 stepdown t2".to_string()), "{:?}", net.log);
    }
}
