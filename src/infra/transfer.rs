use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::domain::{AppError, AppResult, ReadOutcome, TransferPlan};
use crate::ports::{ColabGateway, TerminalUi, TransferService};

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "__pycache__",
    ".venv",
    "venv",
    "node_modules",
    ".ipynb_checkpoints",
    ".idea",
    ".vscode",
];

const IGNORED_EXTS: &[&str] = &["pyc", "pyo"];

pub struct DefaultTransferService {
    gateway: Arc<dyn ColabGateway>,
}

impl DefaultTransferService {
    pub fn new(gateway: Arc<dyn ColabGateway>) -> Self {
        Self { gateway }
    }
}

impl TransferService for DefaultTransferService {
    fn upload_file_smart(
        &self,
        session: Option<&str>,
        local_file: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()> {
        let size_bytes = fs::metadata(local_file)?.len();
        let plan = TransferPlan::for_size(size_bytes);

        match plan {
            TransferPlan::Direct {
                size_bytes,
                size_mb,
            } => {
                ui.println(&format!(
                    "  Size: \x1b[0;33m{size_mb} MB\x1b[0m ({size_bytes} bytes)"
                ));
                ui.println(&format!(
                    "\n\x1b[0;36mUploading:\x1b[0m '{}' -> '{}'...",
                    local_file.display(),
                    remote_dest
                ));
                let rc = self
                    .gateway
                    .upload(session, local_file, remote_dest, false)?;
                if rc == 0 {
                    Ok(())
                } else {
                    Err(AppError::CommandFailed {
                        code: rc,
                        message: "Upload failed".to_string(),
                    })
                }
            }
            TransferPlan::Chunked {
                size_bytes,
                size_mb,
                chunk_size_bytes,
            } => {
                ui.println(&format!(
                    "  Size: \x1b[0;33m{size_mb} MB\x1b[0m ({size_bytes} bytes)"
                ));
                ui.println(&format!(
                    "\n\x1b[0;33mLarge file ({size_mb} MB >= {} MB). Splitting into chunks for safe upload.\x1b[0m",
                    TransferPlan::THRESHOLD_MB
                ));

                match ui.read_line("Split file into chunks? [Y/n, q to cancel]: ", false) {
                    ReadOutcome::Interrupted | ReadOutcome::Eof => {
                        ui.println("\x1b[0;33mUpload cancelled.\x1b[0m");
                        return Err(AppError::Cancelled("Upload cancelled".to_string()));
                    }
                    ReadOutcome::Line(ans) => {
                        let trimmed = ans.trim();
                        if trimmed.eq_ignore_ascii_case("q") {
                            ui.println("\x1b[0;33mUpload cancelled.\x1b[0m");
                            return Err(AppError::Cancelled("Upload cancelled".to_string()));
                        }
                        if trimmed.eq_ignore_ascii_case("n") {
                            ui.println("\n\x1b[0;36mUploading directly...\x1b[0m");
                            let rc =
                                self.gateway
                                    .upload(session, local_file, remote_dest, false)?;
                            return if rc == 0 {
                                Ok(())
                            } else {
                                Err(AppError::CommandFailed {
                                    code: rc,
                                    message: "Direct upload failed".to_string(),
                                })
                            };
                        }
                    }
                }

                ui.println("\n\x1b[0;36m[1/4] Splitting file into chunks...\x1b[0m");
                // RAII TempDir: automatically removed on Drop (including early error returns)
                let tmp_dir = tempfile::Builder::new()
                    .prefix("colab_split_")
                    .tempdir()
                    .map_err(|e| {
                        AppError::Io(format!("Failed to create temporary directory: {e}"))
                    })?;

                let parts = split_file_into_chunks(local_file, tmp_dir.path(), chunk_size_bytes)?;
                if parts.is_empty() {
                    return Err(AppError::Io(
                        "Failed to split file: no chunks created".to_string(),
                    ));
                }

                let total_parts = parts.len();
                let chunk_mb = chunk_size_bytes / 1024 / 1024;
                ui.println(&format!(
                    "\x1b[0;32m✓ Split into {total_parts} parts (~{chunk_mb}M / part).\x1b[0m"
                ));

                ui.println("\n\x1b[0;36m[2/4] Uploading parts to Colab...\x1b[0m");
                for (i, part_path) in parts.iter().enumerate() {
                    let part_name = part_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("part");
                    let remote_part = format!("{remote_dest}_{part_name}.tmp");
                    let part_bytes = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
                    let part_human = format_human_size(part_bytes);

                    ui.println(&format!(
                        "  [{}/{}] Uploading: \x1b[0;33m{}\x1b[0m ({})...",
                        i + 1,
                        total_parts,
                        part_name,
                        part_human
                    ));

                    let rc = self
                        .gateway
                        .upload(session, part_path, &remote_part, true)?;
                    if rc != 0 {
                        ui.println(&format!(
                            "  \x1b[0;31m✗ Failed to upload {part_name}!\x1b[0m"
                        ));
                        return Err(AppError::CommandFailed {
                            code: rc,
                            message: format!("Failed to upload {part_name}"),
                        });
                    }
                }

                drop(tmp_dir);
                ui.println(&format!(
                    "\x1b[0;32m✓ Uploaded all {total_parts} parts!\x1b[0m"
                ));

                ui.println("\n\x1b[0;36m[3/4] Merging parts on Colab...\x1b[0m");
                let merge_code = build_merge_python_script(remote_dest, size_bytes)?;
                let merge_rc = self.gateway.exec(session, &merge_code, Some(180))?;

                if merge_rc == 0 {
                    ui.println(&format!(
                        "\n\x1b[0;32m\x1b[1m✓ [4/4] Complete! File at: \x1b[0;33m{remote_dest}\x1b[0m"
                    ));
                    Ok(())
                } else {
                    ui.println("\n\x1b[0;31mFailed to merge file on Colab!\x1b[0m");
                    Err(AppError::CommandFailed {
                        code: merge_rc,
                        message: "Failed to merge file on Colab".to_string(),
                    })
                }
            }
        }
    }

    fn pack_and_upload_zip(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()> {
        if !local_dir.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "Directory '{}' does not exist",
                local_dir.display()
            )));
        }

        ui.println("\n\x1b[0;36m[1/4] Packing zip archive...\x1b[0m");
        // RAII NamedTempFile: automatically removed on Drop
        let tmp_zip = tempfile::Builder::new()
            .prefix("colab_sync_")
            .suffix(".zip")
            .tempfile()
            .map_err(|e| AppError::Io(format!("Failed to create temporary zip file: {e}")))?;

        let total_files = pack_directory_to_zip(local_dir, tmp_zip.path())?;
        let zip_bytes = fs::metadata(tmp_zip.path())?.len();
        if total_files == 0 || zip_bytes == 0 {
            return Err(AppError::InvalidInput(
                "Directory is empty or contains no valid files to archive".to_string(),
            ));
        }

        ui.println(&format!(
            "\x1b[0;32m✓ Compressed {total_files} file(s) ({}).\x1b[0m",
            format_human_size(zip_bytes)
        ));

        ui.println("\n\x1b[0;36m[2/4] Uploading zip to Colab...\x1b[0m");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let remote_zip = format!("/content/.sync_tmp_{}_{}.zip", std::process::id(), nonce);

        self.upload_file_smart(Some(session), tmp_zip.path(), &remote_zip, ui)?;
        drop(tmp_zip);

        ui.println(&format!(
            "\n\x1b[0;36m[3/4] Extracting into '{remote_dest}'...\x1b[0m"
        ));
        let extract_code = build_extract_python_script(&remote_zip, remote_dest)?;
        let ext_rc = self.gateway.exec(Some(session), &extract_code, Some(180))?;

        if ext_rc == 0 {
            ui.println(&format!(
                "\n\x1b[0;32m\x1b[1m✓ [4/4] Sync complete! Code at: \x1b[0;33m{remote_dest}\x1b[0m"
            ));
            Ok(())
        } else {
            ui.println("\n\x1b[0;31mExtraction failed!\x1b[0m");
            Err(AppError::CommandFailed {
                code: ext_rc,
                message: "Extraction failed on Colab".to_string(),
            })
        }
    }
}

fn split_file_into_chunks(
    local_file: &Path,
    out_dir: &Path,
    chunk_size_bytes: usize,
) -> AppResult<Vec<PathBuf>> {
    let file = File::open(local_file)?;
    let mut reader = BufReader::new(file);
    let mut parts = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut part_idx: usize = 0;

    loop {
        let mut remaining = chunk_size_bytes;
        let part_path = out_dir.join(format!("part_{part_idx:04}"));
        let mut writer: Option<BufWriter<File>> = None;
        let mut wrote_any = false;

        while remaining > 0 {
            let to_read = remaining.min(buf.len());
            let n = reader.read(&mut buf[..to_read])?;
            if n == 0 {
                break;
            }
            if writer.is_none() {
                writer = Some(BufWriter::new(File::create(&part_path)?));
            }
            if let Some(w) = writer.as_mut() {
                w.write_all(&buf[..n])?;
            }
            wrote_any = true;
            remaining -= n;
        }

        if let Some(mut w) = writer {
            w.flush()?;
        }

        if !wrote_any {
            break;
        }

        parts.push(part_path);
        part_idx += 1;
    }

    Ok(parts)
}

fn pack_directory_to_zip(src_dir: &Path, zip_path: &Path) -> AppResult<usize> {
    let zip_file = File::create(zip_path)?;
    let mut zip = ZipWriter::new(zip_file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut total_files = 0usize;
    let mut stack = vec![src_dir.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)?.filter_map(|res| res.ok()).collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let path = entry.path();
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();

            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            if file_type.is_dir() {
                if IGNORED_DIRS.contains(&name_str.as_ref()) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if IGNORED_EXTS.iter().any(|&ig| ext.eq_ignore_ascii_case(ig)) {
                        continue;
                    }
                }
                let rel = path
                    .strip_prefix(src_dir)
                    .map_err(|e| AppError::Io(e.to_string()))?;
                let rel_str = rel.to_string_lossy().replace('\\', "/");

                zip.start_file(rel_str, options)
                    .map_err(|e| AppError::Io(format!("Zip error: {e}")))?;
                let mut f = File::open(&path)?;
                std::io::copy(&mut f, &mut zip)?;
                total_files += 1;
            }
        }
    }

    zip.finish()
        .map_err(|e| AppError::Io(format!("Zip finish error: {e}")))?;
    Ok(total_files)
}

fn build_merge_python_script(remote_dest: &str, expected_size: u64) -> AppResult<String> {
    let dest_json = serde_json::to_string(remote_dest)
        .map_err(|e| AppError::Io(format!("JSON encode error: {e}")))?;
    let pattern_json = serde_json::to_string(&format!("{remote_dest}_part_*.tmp"))
        .map_err(|e| AppError::Io(format!("JSON encode error: {e}")))?;

    Ok(format!(
        r#"import glob, os, sys

dest = {dest_json}
pattern = {pattern_json}
parts = sorted(glob.glob(pattern))

if not parts:
    print('ERROR: Khong tim thay manh file tren Colab!')
    sys.exit(1)

try:
    with open(dest, 'wb') as outfile:
        for p in parts:
            with open(p, 'rb') as infile:
                while True:
                    chunk = infile.read(8 * 1024 * 1024)
                    if not chunk:
                        break
                    outfile.write(chunk)
            os.remove(p)

    sz = os.path.getsize(dest)
    expected = {expected_size}
    if sz == expected:
        print(f'SUCCESS: Gop hoan tat: {{sz}} bytes ({{sz / (1024*1024):.2f}} MB)')
    else:
        print(f'ERROR: Dung luong lech: {{sz}} vs {{expected}}')
        sys.exit(1)
except Exception as e:
    print(f'ERROR: {{e}}')
    sys.exit(1)
"#
    ))
}

fn build_extract_python_script(remote_zip: &str, remote_dest: &str) -> AppResult<String> {
    let zip_json = serde_json::to_string(remote_zip)
        .map_err(|e| AppError::Io(format!("JSON encode error: {e}")))?;
    let target_json = serde_json::to_string(remote_dest)
        .map_err(|e| AppError::Io(format!("JSON encode error: {e}")))?;

    Ok(format!(
        r#"import zipfile, os, sys

zip_path = {zip_json}
target_dir = {target_json}

try:
    os.makedirs(target_dir, exist_ok=True)
    with zipfile.ZipFile(zip_path, 'r') as zf:
        zf.extractall(target_dir)
    os.remove(zip_path)
    count = len(os.listdir(target_dir))
    print(f'SUCCESS: Da giai nen {{count}} muc vao {{target_dir}}')
except Exception as e:
    print(f'ERROR: {{e}}')
    sys.exit(1)
"#
    ))
}

fn format_human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1}G", b / GB)
    } else if b >= MB {
        format!("{:.1}M", b / MB)
    } else if b >= KB {
        format!("{:.1}K", b / KB)
    } else {
        format!("{bytes}B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::ZipArchive;

    #[test]
    fn split_file_into_chunks_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.bin");
        let data: Vec<u8> = (0..1050u32).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &data).unwrap();

        let out_dir = dir.path().join("chunks");
        fs::create_dir(&out_dir).unwrap();

        let parts = split_file_into_chunks(&src, &out_dir, 400).unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(fs::metadata(&parts[0]).unwrap().len(), 400);
        assert_eq!(fs::metadata(&parts[1]).unwrap().len(), 400);
        assert_eq!(fs::metadata(&parts[2]).unwrap().len(), 250);

        let mut reassembled = Vec::new();
        for p in parts {
            reassembled.extend_from_slice(&fs::read(p).unwrap());
        }
        assert_eq!(reassembled, data);
    }

    #[test]
    fn pack_directory_to_zip_ignores_excluded_dirs_and_exts() {
        let src = tempfile::tempdir().unwrap();
        fs::write(src.path().join("main.py"), "print('hi')").unwrap();
        fs::write(src.path().join("cache.pyc"), "bad").unwrap();
        fs::create_dir(src.path().join(".git")).unwrap();
        fs::write(src.path().join(".git/HEAD"), "ref").unwrap();
        fs::create_dir(src.path().join("__pycache__")).unwrap();
        fs::write(src.path().join("__pycache__/a.cpython-311.pyc"), "bad").unwrap();
        fs::create_dir(src.path().join("sub")).unwrap();
        fs::write(src.path().join("sub/lib.rs"), "fn f() {}").unwrap();

        let zip_tmp = tempfile::NamedTempFile::new().unwrap();
        let count = pack_directory_to_zip(src.path(), zip_tmp.path()).unwrap();
        assert_eq!(count, 2);

        let archive = ZipArchive::new(File::open(zip_tmp.path()).unwrap()).unwrap();
        let names: Vec<String> = archive.file_names().map(ToString::to_string).collect();
        assert!(names.contains(&"main.py".to_string()));
        assert!(names.contains(&"sub/lib.rs".to_string()));
        assert!(!names
            .iter()
            .any(|n| n.contains(".git") || n.contains(".pyc")));
    }
}
