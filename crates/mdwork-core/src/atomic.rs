use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use uuid::Uuid;

/// Writes to a sibling temporary file, flushes it to disk, then replaces the
/// target. Never truncates the target in place.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| with_context(err, "create directory", parent))?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document");
    let tmp = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));

    let mut file =
        File::create(&tmp).map_err(|err| with_context(err, "create temporary file", &tmp))?;
    let result = file.write_all(data).and_then(|_| file.sync_all());
    drop(file);

    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(with_context(err, "write temporary file", &tmp));
    }

    if let Err(err) = replace_atomic(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(with_context(err, "target", path));
    }
    Ok(())
}

/// Keep the original error kind while telling the user which path failed.
fn with_context(err: io::Error, stage: &str, path: &Path) -> io::Error {
    io::Error::new(
        err.kind(),
        format!("[{stage}: {}] {err}", path.display()),
    )
}

/// Atomically replaces `target` with an already staged file `tmp`.
#[cfg(windows)]
pub fn replace_atomic(tmp: &Path, target: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
    use windows::core::{HSTRING, PCWSTR};

    let target_w = HSTRING::from(target.to_string_lossy().as_ref());
    let tmp_w = HSTRING::from(tmp.to_string_lossy().as_ref());
    // SAFETY: 源、目标的宽字符串与输出参数均为本次调用内构造的有效值。
    let result = unsafe {
        ReplaceFileW(
            &target_w,
            &tmp_w,
            PCWSTR::null(),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    };

    match result {
        Ok(()) => Ok(()),
        Err(_) if !target.exists() => fs::rename(tmp, target),
        Err(err) => Err(io::Error::other(err)),
    }
}

#[cfg(not(windows))]
pub fn replace_atomic(tmp: &Path, target: &Path) -> io::Result<()> {
    fs::rename(tmp, target)
}
