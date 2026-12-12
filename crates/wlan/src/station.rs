//! Joining one network: authenticate, associate, shake hands, stay. The caller (the supplicant
//! program) feeds it the frames from the access point and the time, and carries out the
//! [`Action`]s in order. Choosing the network and trying again after a failure are its job.

use crate::eapol::{self, GroupKey, Supplicant};
use crate::frame::{self, Bss, Management, STATION_RSN, Security};
use crate::Mac;
use alloc::{vec, vec::Vec};

/// Between attempts at an authentication or association request.
const RETRY_MS: u64 = 500;
const TRIES: u32 = 5;
/// For the access point to complete the 4-way handshake.
const HANDSHAKE_MS: u64 = 5_000;
const LEAVING: u16 = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Transmit this management frame.
    Send(Vec<u8>),
    /// Transmit this EAPOL payload to the access point as a data frame.
    SendEapol(Vec<u8>),
    /// Tell the card it is associated, with this association id.
    Associated { aid: u16 },
    SetPairwiseKey([u8; 16]),
    SetGroupKey(GroupKey),
    /// Data may flow.
    Connected,
    /// The connection is over, or was never made.
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The network is not WPA2-Personal with CCMP.
    Unsupported,
    NoAnswer,
    /// Status code of the refusal.
    Refused(u16),
    /// Usually a wrong passphrase: the access point never got to message 3 or sent a bad one.
    Handshake,
    Downgrade,
    /// Reason code of the deauthentication.
    Deauthenticated(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Authenticating { tries: u32 },
    Associating { tries: u32 },
    Handshaking,
    Connected,
}

pub struct Station {
    own: Mac,
    bss: Bss,
    supplicant: Supplicant,
    state: State,
    deadline: u64,
}

impl Station {
    /// `pmk` is [`crate::crypto::psk`] of the passphrase and the network's name.
    pub fn new(own: Mac, bss: Bss, pmk: [u8; 32]) -> Station {
        let supplicant = Supplicant::new(pmk, own, bss.bssid, &bss.rsn, &STATION_RSN);
        Station { own, bss, supplicant, state: State::Idle, deadline: 0 }
    }

    pub fn connected(&self) -> bool {
        self.state == State::Connected
    }

    /// The card must already be on the network's channel.
    pub fn start(&mut self, now: u64) -> Vec<Action> {
        if self.bss.security != Security::Wpa2Personal {
            return vec![Action::Failed(Failure::Unsupported)];
        }
        self.state = State::Authenticating { tries: 1 };
        self.deadline = now + RETRY_MS;
        vec![Action::Send(frame::auth_request(self.own, self.bss.bssid))]
    }

    fn fail(&mut self, why: Failure) -> Vec<Action> {
        self.state = State::Idle;
        vec![Action::Failed(why)]
    }

    /// A management frame from the air.
    pub fn frame(&mut self, f: &[u8], now: u64) -> Vec<Action> {
        if self.state == State::Idle {
            return Vec::new();
        }
        match (frame::parse_management(f, self.own, self.bss.bssid), self.state) {
            (Some(Management::Auth { status: 0 }), State::Authenticating { .. }) => {
                self.state = State::Associating { tries: 1 };
                self.deadline = now + RETRY_MS;
                vec![Action::Send(frame::assoc_request(self.own, &self.bss))]
            }
            (Some(Management::Assoc { status: 0, aid }), State::Associating { .. }) => {
                self.state = State::Handshaking;
                self.deadline = now + HANDSHAKE_MS;
                vec![Action::Associated { aid }]
            }
            (Some(Management::Auth { status }), State::Authenticating { .. }) | (Some(Management::Assoc { status, .. }), State::Associating { .. }) => {
                self.fail(Failure::Refused(status))
            }
            // Unprotected, so anyone can send one; without management frame protection a
            // station has to believe it.
            (Some(Management::Deauth { reason }), _) => self.fail(Failure::Deauthenticated(reason)),
            _ => Vec::new(),
        }
    }

    /// An EAPOL payload from the access point. `nonce`: 32 fresh random bytes.
    pub fn eapol(&mut self, packet: &[u8], nonce: [u8; 32]) -> Vec<Action> {
        if !matches!(self.state, State::Handshaking | State::Connected) {
            return Vec::new();
        }
        let out = match self.supplicant.receive(packet, nonce) {
            Ok(out) => out,
            // A forged frame must not end a working connection, or the handshake.
            Err(eapol::Error::Ignored | eapol::Error::BadMic) => return Vec::new(),
            Err(eapol::Error::Downgrade) => {
                let mut actions = self.leave();
                actions.push(Action::Failed(Failure::Downgrade));
                return actions;
            }
        };
        let mut actions = Vec::new();
        actions.extend(out.reply.map(Action::SendEapol));
        actions.extend(out.pairwise.map(Action::SetPairwiseKey));
        actions.extend(out.group.map(Action::SetGroupKey));
        if out.done && self.state == State::Handshaking {
            self.state = State::Connected;
            actions.push(Action::Connected);
        }
        actions
    }

    /// Call every 100 ms or so.
    pub fn tick(&mut self, now: u64) -> Vec<Action> {
        if now < self.deadline {
            return Vec::new();
        }
        match self.state {
            State::Authenticating { tries } if tries < TRIES => {
                self.state = State::Authenticating { tries: tries + 1 };
                self.deadline = now + RETRY_MS;
                vec![Action::Send(frame::auth_request(self.own, self.bss.bssid))]
            }
            State::Associating { tries } if tries < TRIES => {
                self.state = State::Associating { tries: tries + 1 };
                self.deadline = now + RETRY_MS;
                vec![Action::Send(frame::assoc_request(self.own, &self.bss))]
            }
            State::Authenticating { .. } | State::Associating { .. } => self.fail(Failure::NoAnswer),
            State::Handshaking => self.fail(Failure::Handshake),
            State::Idle | State::Connected => Vec::new(),
        }
    }

    /// Say goodbye.
    pub fn leave(&mut self) -> Vec<Action> {
        if self.state == State::Idle {
            return Vec::new();
        }
        self.state = State::Idle;
        vec![Action::Send(frame::deauth(self.own, self.bss.bssid, LEAVING))]
    }
}
