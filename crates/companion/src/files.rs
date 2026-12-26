use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use rdp_use_protocol::dvc::{DvcErrorCode, DvcPayload, FileEncoding, FileEntry};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::idempotency::hex_lower;

#[derive(Debug)]
struct StagedWrite {
    temp_path: PathBuf,
    total_size: u64,
    expected_sha256: String,
    written: u64,
    overwrite: bool,
}

#[derive(Default)]
pub struct FileService {
    staged: HashMap<PathBuf, StagedWrite>,
}

impl FileService {
    pub fn file_read(
        &self,
        path: &str,
        offset: u64,
        max_bytes: u32,
        encoding: FileEncoding,
    ) -> DvcPayload {
        let target = Path::new(path);
        if !target.is_absolute() {
            return err(
                DvcErrorCode::InvalidRequest,
                "file_read requires an absolute path",
            );
        }
        let mut file = match File::open(target) {
            Ok(f) => f,
            Err(e) => return err(DvcErrorCode::IoError, format!("cannot open file: {e}")),
        };
        let meta = match file.metadata() {
            Ok(m) => m,
            Err(e) => return err(DvcErrorCode::IoError, format!("cannot stat file: {e}")),
        };
        let file_size = meta.len();
        let clamped_offset = offset.min(file_size);
        if let Err(e) = file.seek(SeekFrom::Start(clamped_offset)) {
            return err(DvcErrorCode::IoError, format!("seek failed: {e}"));
        }
        let mut buf = vec![0_u8; max_bytes as usize];
        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(e) => return err(DvcErrorCode::IoError, format!("read failed: {e}")),
        };
        buf.truncate(n);
        let next_offset = clamped_offset + n as u64;
        let eof = next_offset >= file_size;
        let whole_sha256 = if eof {
            match sha256_file(target) {
                Ok(digest) => Some(digest),
                Err(e) => return err(DvcErrorCode::IoError, format!("hash failed: {e}")),
            }
        } else {
            None
        };

        let data = match encoding {
            FileEncoding::Utf8 => match String::from_utf8(buf) {
                Ok(s) => s,
                Err(_) => {
                    return err(
                        DvcErrorCode::InvalidRequest,
                        "slice is not valid UTF-8; use base64 encoding",
                    );
                }
            },
            FileEncoding::Base64 => STANDARD.encode(&buf),
        };

        DvcPayload::Ok {
            result: json!({
                "path": path,
                "offset": clamped_offset,
                "bytesRead": n,
                "nextOffset": next_offset,
                "fileSize": file_size,
                "eof": eof,
                "sha256": whole_sha256,
                "data": data,
            }),
        }
    }

    pub fn file_list(&self, path: &str, limit: u32) -> DvcPayload {
        let dir = Path::new(path);
        if !dir.is_absolute() {
            return err(
                DvcErrorCode::InvalidRequest,
                "file_list requires an absolute path",
            );
        }
        let read_dir = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) => return err(DvcErrorCode::IoError, format!("cannot read directory: {e}")),
        };
        let mut entries = Vec::new();
        for item in read_dir {
            let Ok(entry) = item else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().ok();
            entries.push(FileEntry {
                name,
                is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.as_ref().map_or(0, |m| m.len()),
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let cap = limit.max(1) as usize;
        let truncated = entries.len() > cap;
        entries.truncate(cap);
        DvcPayload::Ok {
            result: json!({
                "path": path,
                "entries": entries,
                "truncated": truncated,
            }),
        }
    }

    pub fn file_write(
        &mut self,
        path: &str,
        offset: u64,
        data_base64: &str,
        total_size: u64,
        expected_sha256: &str,
        overwrite: bool,
    ) -> DvcPayload {
        let dest = PathBuf::from(path);
        if !dest.is_absolute() {
            return err(
                DvcErrorCode::InvalidRequest,
                "file_write requires an absolute path",
            );
        }
        let Some(parent) = dest.parent() else {
            return err(
                DvcErrorCode::InvalidRequest,
                "destination has no parent directory",
            );
        };
        if dest.exists() && !overwrite {
            return err(
                DvcErrorCode::OverwriteRequired,
                "destination already exists; pass overwrite: true to replace",
            );
        }
        let bytes = match STANDARD.decode(data_base64) {
            Ok(b) => b,
            Err(_) => return err(DvcErrorCode::InvalidRequest, "invalid base64 data"),
        };

        let expected_lower = expected_sha256.to_ascii_lowercase();
        let reset_stage = match self.staged.get(&dest) {
            Some(s) => {
                offset == 0 || s.total_size != total_size || s.expected_sha256 != expected_lower
            }
            None => true,
        };
        if reset_stage {
            if offset != 0 {
                return err(
                    DvcErrorCode::OffsetGap,
                    "chunk offset does not match staged write offset (expected 0)",
                );
            }
            if let Some(old) = self.staged.remove(&dest) {
                let _ = fs::remove_file(&old.temp_path);
            }
            if let Err(e) = fs::create_dir_all(parent) {
                return err(
                    DvcErrorCode::IoError,
                    format!("cannot create parent dir: {e}"),
                );
            }
            let temp_path = parent.join(format!(".rdp-use-stage-{}.tmp", Uuid::new_v4()));
            if let Err(e) = File::create(&temp_path) {
                return err(
                    DvcErrorCode::IoError,
                    format!("cannot create staging file: {e}"),
                );
            }
            self.staged.insert(
                dest.clone(),
                StagedWrite {
                    temp_path,
                    total_size,
                    expected_sha256: expected_lower.clone(),
                    written: 0,
                    overwrite,
                },
            );
        }

        let staged = self.staged.get_mut(&dest).expect("staged write present");
        if offset != staged.written {
            return err(
                DvcErrorCode::OffsetGap,
                format!("offset gap: expected {}, got {offset}", staged.written),
            );
        }
        if staged.written.saturating_add(bytes.len() as u64) > staged.total_size {
            return err(
                DvcErrorCode::InvalidRequest,
                "chunk exceeds declared totalSize",
            );
        }
        let mut file = match OpenOptions::new().append(true).open(&staged.temp_path) {
            Ok(f) => f,
            Err(e) => {
                return err(
                    DvcErrorCode::IoError,
                    format!("cannot open staging file: {e}"),
                );
            }
        };
        if let Err(e) = file.write_all(&bytes) {
            return err(DvcErrorCode::IoError, format!("write failed: {e}"));
        }
        staged.written += bytes.len() as u64;
        staged.overwrite = staged.overwrite || overwrite;

        if staged.written < staged.total_size {
            return DvcPayload::Ok {
                result: json!({
                    "path": path,
                    "published": false,
                    "durableOffset": staged.written,
                    "totalSize": staged.total_size,
                }),
            };
        }

        // Complete: verify whole-file SHA-256 before atomic publish.
        let staged = self.staged.remove(&dest).expect("staged write present");
        let actual_sha256 = match sha256_file(&staged.temp_path) {
            Ok(d) => d,
            Err(e) => {
                let _ = fs::remove_file(&staged.temp_path);
                return err(DvcErrorCode::IoError, format!("hash failed: {e}"));
            }
        };
        if actual_sha256 != staged.expected_sha256 {
            let _ = fs::remove_file(&staged.temp_path);
            return err(
                DvcErrorCode::DigestMismatch,
                format!(
                    "SHA-256 mismatch: expected {}, got {actual_sha256}",
                    staged.expected_sha256
                ),
            );
        }
        if dest.exists() && !staged.overwrite {
            let _ = fs::remove_file(&staged.temp_path);
            return err(
                DvcErrorCode::OverwriteRequired,
                "destination already exists; pass overwrite: true to replace",
            );
        }
        if let Err(e) = fs::rename(&staged.temp_path, &dest) {
            let _ = fs::remove_file(&staged.temp_path);
            return err(DvcErrorCode::IoError, format!("atomic publish failed: {e}"));
        }
        DvcPayload::Ok {
            result: json!({
                "path": path,
                "published": true,
                "durableOffset": staged.written,
                "totalSize": staged.total_size,
                "sha256": actual_sha256,
            }),
        }
    }
}

pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn err(code: DvcErrorCode, message: impl Into<String>) -> DvcPayload {
    DvcPayload::Error {
        code,
        message: message.into(),
    }
}
