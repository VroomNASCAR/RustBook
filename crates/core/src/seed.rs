//! Space IDs and the starter notes a new notebook begins with.

use serde_json::Map;

use crate::model::{Note, Space};
use crate::time::format_iso;

const MINUTE: i64 = 60 * 1000;
const HOUR: i64 = 60 * MINUTE;

/// 18 random bytes, base64url without padding: 144 bits of unguessability.
pub fn new_space_id() -> String {
    base64_url_no_pad(&random_bytes())
}

#[cfg(not(target_arch = "wasm32"))]
fn random_bytes() -> [u8; 18] {
    use rand::RngCore;
    let mut bytes = [0u8; 18];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

#[cfg(target_arch = "wasm32")]
fn random_bytes() -> [u8; 18] {
    let mut bytes = [0u8; 18];
    getrandom::getrandom(&mut bytes).expect("cryptographic randomness is available in browsers");
    bytes
}

fn base64_url_no_pad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

/// A short note id such as `n_1a2b3c4d5e6f7890`.
pub fn new_note_id() -> String {
    let raw: String = uuid::Uuid::new_v4().simple().to_string().chars().take(16).collect();
    format!("n_{raw}")
}

pub fn create_blank_space() -> Space {
    let at = crate::time::now_iso();
    Space {
        id: new_space_id(),
        revision: 0,
        notes: vec![],
        created_at: at.clone(),
        updated_at: at,
        extra: Map::new(),
    }
}

pub fn create_seed_space() -> Space {
    let now = time::OffsetDateTime::now_utc();
    let at = format_iso(now);
    let ago = |ms: i64| format_iso(now - time::Duration::milliseconds(ms));

    Space {
        id: new_space_id(),
        revision: 0,
        notes: vec![
            Note {
                id: new_note_id(),
                title: "Welcome".into(),
                body: "This is your shared notepad.\n\nNew note → write → it saves automatically.\n\nOpen the link on your iPhone, Mac, or Windows PC and it stays in sync.".into(),
                created_at: ago(2 * HOUR),
                updated_at: ago(2 * HOUR),
                blocks: None,
                marks: None,
            },
            Note {
                id: new_note_id(),
                title: "Project ideas".into(),
                body: "• A tiny reading app\n• Something for the garden\n• A better grocery list\n".into(),
                created_at: ago(30 * MINUTE),
                updated_at: ago(30 * MINUTE),
                blocks: None,
                marks: None,
            },
        ],
        created_at: at.clone(),
        updated_at: at,
        extra: Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_ids_are_24_url_safe_chars() {
        let id = new_space_id();
        assert_eq!(id.len(), 24);
        assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(id, new_space_id());
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_url_no_pad(b"f"), "Zg");
        assert_eq!(base64_url_no_pad(b"fo"), "Zm8");
        assert_eq!(base64_url_no_pad(b"foo"), "Zm9v");
        assert_eq!(base64_url_no_pad(&[0xfb, 0xff, 0xfe]), "-__-");
    }

    #[test]
    fn seed_space_has_two_notes() {
        let space = create_seed_space();
        assert_eq!(space.notes.len(), 2);
        assert_eq!(space.notes[0].title, "Welcome");
        assert!(space.notes.iter().all(|n| crate::ops::is_id(&n.id)));
    }
}
