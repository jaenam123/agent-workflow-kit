use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const RATE_WINDOW: Duration = Duration::from_secs(10 * 60);

pub fn token_matches(expected: &str, submitted: &str) -> bool {
    let a = Sha256::digest(expected.as_bytes());
    let b = Sha256::digest(submitted.as_bytes());
    bool::from(a.ct_eq(&b))
}

#[derive(Default)]
pub struct Auth {
    sessions: HashMap<String, (Instant, Option<IpAddr>)>,
    failures: HashMap<IpAddr, VecDeque<Instant>>,
}

impl Auth {
    pub fn issue(&mut self, now: Instant) -> std::io::Result<String> {
        self.issue_for_peer(None, now, SESSION_TTL)
    }

    pub(crate) fn issue_for_peer(
        &mut self,
        ip: Option<IpAddr>,
        now: Instant,
        ttl: Duration,
    ) -> std::io::Result<String> {
        self.sessions.retain(|_, (expiry, _)| *expiry > now);
        let id = crate::random_hex(32)?;
        self.sessions.insert(id.clone(), (now + ttl, ip));
        Ok(id)
    }

    pub(crate) fn has_session(&self, ip: IpAddr, now: Instant) -> bool {
        self.sessions
            .values()
            .any(|&(expiry, peer)| peer == Some(ip) && expiry > now)
    }

    pub fn valid(&mut self, cookie: Option<&str>, now: Instant) -> bool {
        self.sessions.retain(|_, (expiry, _)| *expiry > now);
        let Some(cookie) = cookie else {
            return false;
        };
        let mut values = cookie.split(';').filter_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            (key == "wpw_session").then_some(value)
        });
        let Some(id) = values.next() else {
            return false;
        };
        if values.next().is_some() || id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        self.sessions.contains_key(id)
    }

    pub fn limited(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.failures.retain(|_, attempts| {
            while attempts
                .front()
                .is_some_and(|at| now.saturating_duration_since(*at) >= RATE_WINDOW)
            {
                attempts.pop_front();
            }
            !attempts.is_empty()
        });
        self.failures
            .get(&ip)
            .is_some_and(|attempts| attempts.len() >= 5)
    }

    pub fn failed(&mut self, ip: IpAddr, now: Instant) {
        self.failures.entry(ip).or_default().push_back(now);
    }

    pub fn revoke(&mut self, cookie: &str) {
        for part in cookie.split(';') {
            if let Some(("wpw_session", id)) = part.trim().split_once('=') {
                self.sessions.remove(id);
            }
        }
    }
}

pub fn session_cookie(id: &str) -> String {
    session_cookie_for(id, SESSION_TTL)
}

pub(crate) fn session_cookie_for(id: &str, ttl: Duration) -> String {
    format!(
        "wpw_session={id}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        ttl.as_secs()
    )
}

pub fn csrf_valid(header: Option<&str>, content_type: Option<&str>) -> bool {
    header == Some("1")
        && content_type.is_some_and(|t| {
            t.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_session_expires_at_twelve_hours_while_token_session_remains_valid() {
        let mut auth = Auth::default();
        let now = Instant::now();
        let peer = IpAddr::from([127, 0, 0, 1]);
        let id = auth
            .issue_for_peer(Some(peer), now, crate::ticket::SESSION_TTL)
            .unwrap();
        let ticket = format!("wpw_session={id}");
        let token = session_cookie(&auth.issue(now).unwrap());
        let expiry = now + Duration::from_secs(43200);
        assert!(auth.valid(Some(&ticket), expiry - Duration::from_nanos(1)));
        assert!(!auth.has_session(peer, expiry));
        assert!(!auth.valid(Some(&ticket), expiry));
        assert!(auth.valid(Some(&token), expiry));
    }
}
