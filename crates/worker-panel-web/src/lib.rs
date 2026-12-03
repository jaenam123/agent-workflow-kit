pub mod appindex;
pub mod auth;
pub mod config;
mod models;
pub mod presets;
pub mod server;
pub mod settings;
pub mod store;
pub mod t3index;
mod template;
pub mod ticket;
pub mod usage;

pub fn random_hex(bytes: usize) -> std::io::Result<String> {
    let mut data = vec![0; bytes];
    getrandom::getrandom(&mut data).map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(data.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("UTC timestamp is representable")
}
