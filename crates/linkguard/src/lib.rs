//! Decides whether a network link that was set up in a new way works, or must be set up the
//! proven way again. The kernel's network task feeds it what it sees and does what it says.
//!
//! Proof that a setup works is replies from the gateway to ARP requests: they only come back if
//! our frames got out and theirs got in. A frame merely addressed to us proves nothing about
//! sending (other machines retransmit to a card that has gone mute).

#![cfg_attr(not(test), no_std)]

/// Milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// For the link to come up at all.
    pub link: u64,
    /// After link-up, before anything counts (the link may still drop and renegotiate).
    pub settle: u64,
    /// From link-up and the first frame sent, for the proof to arrive.
    pub confirm: u64,
    /// From the first link-up, for a link that keeps dropping.
    pub total: u64,
    /// Between two probes.
    pub probe: u64,
    /// Replies needed.
    pub replies: u64,
}

pub const TIMING: Timing = Timing { link: 20_000, settle: 3_000, confirm: 30_000, total: 90_000, probe: 500, replies: 5 };

#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    pub now: u64,
    pub link: bool,
    /// Running totals: frames handed to the card, and ARP replies addressed to us.
    pub sent: u64,
    pub replies: u64,
    /// There is a gateway to probe.
    pub gateway: bool,
    /// An address was configured since the trial began (on a network without a gateway, the
    /// DHCP lease is the proof).
    pub leased: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NoLink,
    NoLease,
    NoReply,
    Unstable,
}

impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Reason::NoLink => "no link",
            Reason::NoLease => "no address arrived",
            Reason::NoReply => "the gateway does not answer",
            Reason::Unstable => "the link keeps dropping",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Wait,
    /// Send an ARP request to the gateway.
    Probe,
    /// It works; stop watching.
    Confirm,
    /// Set the card up the proven way.
    GiveUp(Reason),
}

#[derive(Clone, Copy, Debug)]
pub struct Guard {
    timing: Timing,
    started: u64,
    first_up: Option<u64>,
    dropped: bool,
    /// Since when the link has been up this time, and what had been sent by then.
    up: Option<(u64, u64)>,
    /// When the first frame went out while up.
    sending: Option<u64>,
    /// Replies already counted when the link had settled.
    baseline: Option<u64>,
    next_probe: u64,
}

impl Guard {
    pub fn new(now: u64, timing: Timing) -> Guard {
        Guard { timing, started: now, first_up: None, dropped: false, up: None, sending: None, baseline: None, next_probe: 0 }
    }

    pub fn poll(&mut self, i: Input) -> Action {
        let t = self.timing;
        if self.dropped && self.first_up.is_some_and(|f| i.now >= f + t.total) {
            return Action::GiveUp(Reason::Unstable);
        }
        if !i.link {
            self.dropped |= self.up.is_some();
            (self.up, self.sending, self.baseline) = (None, None, None);
            return match self.first_up {
                None if i.now >= self.started + t.link => Action::GiveUp(Reason::NoLink),
                _ => Action::Wait,
            };
        }
        self.first_up.get_or_insert(i.now);
        let (up_since, sent_before) = *self.up.get_or_insert((i.now, i.sent));
        if i.sent > sent_before {
            self.sending.get_or_insert(i.now);
        }
        if i.now < up_since + t.settle {
            return Action::Wait;
        }
        let baseline = *self.baseline.get_or_insert(i.replies);
        if i.gateway {
            if i.replies - baseline >= t.replies {
                return Action::Confirm;
            }
        } else if i.leased {
            return Action::Confirm;
        }
        // With nothing sending there is nothing to judge by.
        if self.sending.is_some_and(|s| i.now >= s + t.confirm) {
            return Action::GiveUp(if i.gateway { Reason::NoReply } else { Reason::NoLease });
        }
        if i.gateway && i.now >= self.next_probe {
            self.next_probe = i.now + t.probe;
            return Action::Probe;
        }
        Action::Wait
    }
}

/// How long a link must have been gone for its return to count as a cable being plugged in:
/// longer than a renegotiation takes.
pub const UNPLUGGED: u64 = 5_000;

/// Notices a cable being plugged in, so that a setup that was given up (or never had a cable to
/// be tried on) can be tried again. Resetting the card drops the link too, and that return must
/// not count, or every fallback would start the next trial: after a reset the link has
/// [`Timing::link`] to come back by itself.
#[derive(Clone, Copy, Debug)]
pub struct Replug {
    /// Without a link since when, and how long that has to last to count.
    down: Option<(u64, u64)>,
}

impl Replug {
    /// The card has just been set up (or reset) and has no link yet.
    pub fn new(now: u64) -> Replug {
        Replug { down: Some((now, TIMING.link)) }
    }

    /// Feed it what the link does: true when a cable has just been plugged in.
    pub fn poll(&mut self, now: u64, link: bool) -> bool {
        match (link, self.down) {
            (true, Some((since, needed))) => {
                self.down = None;
                now - since >= needed
            }
            (false, None) => {
                self.down = Some((now, UNPLUGGED));
                false
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the guard every 100 ms until it decides; `world(now, probes)` describes the network.
    fn run(world: impl Fn(u64, u64) -> Input) -> (Action, u64) {
        let mut guard = Guard::new(0, TIMING);
        let mut probes = 0;
        for step in 0..3000u64 {
            let now = step * 100;
            match guard.poll(Input { now, ..world(now, probes) }) {
                Action::Wait => {}
                Action::Probe => probes += 1,
                decided => return (decided, now),
            }
        }
        panic!("undecided");
    }

    fn up() -> Input {
        Input { link: true, gateway: true, ..Input::default() }
    }

    #[test]
    fn a_gateway_that_answers_confirms() {
        let (action, at) = run(|now, probes| Input { sent: now / 100, replies: probes, ..up() });
        assert_eq!(action, Action::Confirm);
        assert!(at < 10_000, "{at}");
    }

    #[test]
    fn silence_gives_up_after_the_confirm_time() {
        let (action, at) = run(|now, _| Input { sent: now / 100, ..up() });
        assert_eq!(action, Action::GiveUp(Reason::NoReply));
        assert!((30_000..40_000).contains(&at), "{at}");
    }

    #[test]
    fn no_lease_without_a_reply_gives_up() {
        let (action, _) = run(|now, _| Input { link: true, sent: now / 2000, ..Input::default() });
        assert_eq!(action, Action::GiveUp(Reason::NoLease));
    }

    #[test]
    fn a_lease_confirms_without_a_gateway() {
        let (action, _) = run(|now, _| Input { link: true, sent: now / 100, leased: now > 5000, ..Input::default() });
        assert_eq!(action, Action::Confirm);
    }

    #[test]
    fn the_clock_for_proof_waits_until_something_sends() {
        // Userland comes up a minute after the link: no verdict before it has tried.
        let (action, at) = run(|now, probes| Input { link: true, sent: (now > 60_000) as u64 * now, replies: probes, gateway: now > 62_000, ..Input::default() });
        assert_eq!(action, Action::Confirm);
        assert!(at > 62_000, "{at}");
    }

    #[test]
    fn no_link_and_a_flapping_link() {
        assert_eq!(run(|_, _| Input::default()), (Action::GiveUp(Reason::NoLink), 20_000));
        let (action, _) = run(|now, _| Input { link: now % 2000 < 1500, sent: now / 100, gateway: true, ..Input::default() });
        assert_eq!(action, Action::GiveUp(Reason::Unstable));
    }

    #[test]
    fn plugging_a_cable_in_counts() {
        // Booted without one, plugged in a minute later.
        let mut r = Replug::new(0);
        assert!(!r.poll(30_000, false));
        assert!(r.poll(60_000, true));
        assert!(!r.poll(61_000, true));
        // Pulled out and put back.
        assert!(!r.poll(70_000, false));
        assert!(!r.poll(74_000, false));
        assert!(r.poll(76_000, true));
    }

    #[test]
    fn a_renegotiation_or_our_own_reset_does_not_count() {
        // The link of a card with its cable in, after boot.
        let mut r = Replug::new(0);
        assert!(!r.poll(4_000, true));
        // A short drop.
        assert!(!r.poll(10_000, false));
        assert!(!r.poll(13_000, true));
        // A reset, whose link takes a while to return.
        r = Replug::new(20_000);
        assert!(!r.poll(20_100, false));
        assert!(!r.poll(32_000, true));
    }

    #[test]
    fn replies_from_before_the_link_settled_do_not_count() {
        let (action, _) = run(|now, _| Input { sent: now / 100, replies: 100, ..up() });
        assert_eq!(action, Action::GiveUp(Reason::NoReply));
    }
}
