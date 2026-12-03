use sha2::{Digest, Sha256};

pub fn from_thread_id(raw: &str) -> Option<String> {
    let id = raw.trim();
    if id.is_empty() {
        return None;
    }
    if (5..=61).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        Some(format!("t3-{id}"))
    } else {
        let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
        Some(format!("t3-{}", &hash[..32]))
    }
}

pub fn from_env() -> Option<String> {
    from_thread_id(&std::env::var("T3CODE_THREAD_ID").ok()?)
}
