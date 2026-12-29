//! The encrypted file limit is larger than a single JSON request, even before Base64.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;
use uuid::Uuid;

use crate::commands::account::MAX_IMPORT_FILE_BYTES;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UploadEncryptedArgs {
    #[serde(alias = "contents_base64")]
    contents_base64: String,
    passphrase: Option<String>,
    chunk: Option<Chunk>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    upload_id: Option<String>,
    offset: usize,
    total: usize,
}

struct Pending {
    id: String,
    total: usize,
    bytes: Vec<u8>,
    updated: Instant,
}

/// At most one incomplete encrypted file per server. A fresh upload replaces
/// abandoned data. An older tab cannot append to the replacement.
#[derive(Clone, Default)]
pub(super) struct BackupUpload(Arc<Mutex<Option<Pending>>>);

pub(super) enum Received {
    Pending(String),
    Complete(Vec<u8>, Option<String>),
}

impl BackupUpload {
    pub(super) fn receive(&self, args: UploadEncryptedArgs) -> Result<Received, String> {
        let bytes = STANDARD
            .decode(args.contents_base64)
            .map_err(|error| format!("Failed to decode uploaded backup: {error}"))?;
        let Some(chunk) = args.chunk else {
            // Preserve the single-request API for small files.
            return Ok(Received::Complete(bytes, args.passphrase));
        };
        if chunk.total > MAX_IMPORT_FILE_BYTES as usize
            || bytes.is_empty()
            || bytes.len() > chunk.total.saturating_sub(chunk.offset)
        {
            return Err("Invalid backup chunk size".into());
        }

        let mut slot = self.0.lock().map_err(|_| "Backup upload unavailable")?;
        if chunk.offset == 0 && chunk.upload_id.is_none() {
            if bytes.len() == chunk.total {
                return Ok(Received::Complete(bytes, args.passphrase));
            }
            let id = Uuid::new_v4().to_string();
            *slot = Some(Pending {
                id: id.clone(),
                total: chunk.total,
                bytes,
                updated: Instant::now(),
            });
            return Ok(Received::Pending(id));
        }
        let pending = slot
            .as_mut()
            .filter(|p| {
                Some(&p.id) == chunk.upload_id.as_ref()
                    && p.total == chunk.total
                    && p.bytes.len() == chunk.offset
                    && p.updated.elapsed() < Duration::from_secs(300)
            })
            .ok_or("Backup upload interrupted. Select the file again.")?;
        pending.bytes.extend_from_slice(&bytes);
        pending.updated = Instant::now();
        if pending.bytes.len() == pending.total {
            Ok(Received::Complete(
                slot.take().unwrap().bytes,
                args.passphrase,
            ))
        } else {
            Ok(Received::Pending(pending.id.clone()))
        }
    }
}
