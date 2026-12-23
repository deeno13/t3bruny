//! The proxy is its own auth server towards T3 Code: it pairs the desktop app with a one-time
//! code, issues it a bearer token and short-lived tickets for its sockets and streams. The
//! machine only ever sees the proxy's own token, so pairing works while it is Paused. Adapted
//! from t3boat (see NOTICE).

use crate::clock::SharedClock;
use axum::http::{HeaderMap, header};
use base64::Engine;
use chrono::{DateTime, TimeDelta, Utc};
use rand::RngCore;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Mutex;

const PAIRING_TTL: TimeDelta = TimeDelta::minutes(15);
const TICKET_TTL: TimeDelta = TimeDelta::minutes(5);

pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// What a ticket opens, as T3 Code names it when it asks for one.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TicketUse {
    /// The RPC socket.
    Rpc,
    /// Device and browser-preview streams, dictation and the preview tunnel.
    Media,
}

/// Pairing codes and tickets. They live in memory only: a restart makes T3 Code ask for another
/// ticket, not pair again.
pub struct Auth {
    clock: SharedClock,
    pairing: Mutex<Option<(String, DateTime<Utc>)>>,
    tickets: Mutex<HashMap<String, (TicketUse, DateTime<Utc>)>>,
}

impl Auth {
    pub fn new(clock: SharedClock) -> Self {
        Self {
            clock,
            pairing: Mutex::default(),
            tickets: Mutex::default(),
        }
    }

    /// Replaces the code before it.
    pub fn new_pairing_code(&self) -> String {
        let code = random_token();
        *self.pairing.lock().unwrap() = Some((code.clone(), self.clock.now() + PAIRING_TTL));
        code
    }

    /// One-time: a code works once.
    pub fn redeem_pairing_code(&self, code: &str) -> bool {
        let now = self.clock.now();
        let mut pairing = self.pairing.lock().unwrap();
        pairing
            .take_if(|(expected, expires)| expected == code && now < *expires)
            .is_some()
    }

    /// The ticket and when it expires.
    pub fn issue_ticket(&self, opens: TicketUse) -> (String, DateTime<Utc>) {
        let ticket = random_token();
        let now = self.clock.now();
        let expires = now + TICKET_TTL;
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, (_, expires)| now < *expires);
        tickets.insert(ticket.clone(), (opens, expires));
        (ticket, expires)
    }

    /// A ticket opens only what it was issued for. An RPC ticket opens one socket; a media
    /// ticket serves every request of a stream until it expires, as T3's own does.
    pub fn check_ticket(&self, ticket: &str, opens: TicketUse) -> bool {
        let now = self.clock.now();
        let mut tickets = self.tickets.lock().unwrap();
        let valid = tickets
            .get(ticket)
            .is_some_and(|(issued_for, expires)| *issued_for == opens && now < *expires);
        if valid && opens == TicketUse::Rpc {
            tickets.remove(ticket);
        }
        valid
    }
}

/// The client's access token. T3 Code 0.1.11 sends it as `DPoP <token>` on direct connections.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("DPoP "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use std::time::Duration;

    #[test]
    fn the_token_is_read_from_bearer_and_dpop_authorization() {
        let token_in = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, value.parse().unwrap());
            bearer(&headers).map(str::to_owned)
        };
        assert_eq!(token_in("Bearer abc").as_deref(), Some("abc"));
        assert_eq!(token_in("DPoP abc").as_deref(), Some("abc"));
        assert_eq!(token_in("Basic abc"), None);
    }

    #[test]
    fn a_ticket_opens_only_what_it_was_issued_for() {
        let auth = Auth::new(FakeClock::new(DateTime::UNIX_EPOCH));
        let (rpc, _) = auth.issue_ticket(TicketUse::Rpc);
        assert!(!auth.check_ticket(&rpc, TicketUse::Media));
        assert!(auth.check_ticket(&rpc, TicketUse::Rpc));
        assert!(
            !auth.check_ticket(&rpc, TicketUse::Rpc),
            "one socket per RPC ticket"
        );

        let (media, _) = auth.issue_ticket(TicketUse::Media);
        assert!(!auth.check_ticket(&media, TicketUse::Rpc));
        assert!(auth.check_ticket(&media, TicketUse::Media));
        assert!(
            auth.check_ticket(&media, TicketUse::Media),
            "a stream makes many requests"
        );
    }

    #[test]
    fn codes_and_tickets_expire() {
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let auth = Auth::new(clock.clone());
        let (ticket, _) = auth.issue_ticket(TicketUse::Media);
        clock.advance(Duration::from_secs(5 * 60 - 1));
        assert!(auth.check_ticket(&ticket, TicketUse::Media));
        clock.advance(Duration::from_secs(1));
        assert!(!auth.check_ticket(&ticket, TicketUse::Media));

        let code = auth.new_pairing_code();
        clock.advance(Duration::from_secs(15 * 60));
        assert!(!auth.redeem_pairing_code(&code));
    }

    #[test]
    fn a_pairing_code_works_once_and_only_the_latest_does() {
        let auth = Auth::new(FakeClock::new(DateTime::UNIX_EPOCH));
        let first = auth.new_pairing_code();
        let second = auth.new_pairing_code();
        assert!(!auth.redeem_pairing_code(&first));
        assert!(auth.redeem_pairing_code(&second));
        assert!(!auth.redeem_pairing_code(&second));
    }
}
