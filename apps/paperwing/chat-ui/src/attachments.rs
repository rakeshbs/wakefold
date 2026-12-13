//! Wire types shared by the composer and the upload endpoints.
use serde::{Deserialize, Serialize};

/// Maximum raw bytes in one resumable upload request.
pub const UPLOAD_CHUNK: usize = 1024 * 1024;

/// Limits advertised and enforced by the selected daemon.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AttachmentLimits {
    pub max_file_bytes: u64,
    pub max_message_bytes: u64,
    pub max_files: usize,
}

impl Default for AttachmentLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 500_000_000,
            max_message_bytes: 2_000_000_000,
            max_files: 32,
        }
    }
}

impl AttachmentLimits {
    /// Check a batch without trusting client-supplied totals.
    ///
    /// # Errors
    /// Reports the first limit exceeded, including an overflowing sum.
    pub fn check(self, sizes: impl IntoIterator<Item = u64>) -> Result<(), &'static str> {
        let mut total = 0u64;
        for (index, size) in sizes.into_iter().enumerate() {
            if index >= self.max_files {
                return Err("Too many attachments for one message.");
            }
            if size > self.max_file_bytes {
                return Err("An attachment exceeds the server's file size limit.");
            }
            total = total
                .checked_add(size)
                .filter(|&n| n <= self.max_message_bytes)
                .ok_or("Attachments exceed the server's message size limit.")?;
        }
        Ok(())
    }
}

/// Identity of one file during transfer. Never includes the local path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadFile {
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// A workspace-relative file description saved with the user message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub mime_type: String,
}
