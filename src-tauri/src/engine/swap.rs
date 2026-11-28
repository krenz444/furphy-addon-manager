use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;
use uuid::Uuid;
use crate::logging::append_app_log;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct SwapTransactionJournal {
    pub tx_id: String,
    pub created_at_utc: String,
    pub candidate_folders: Vec<String>,
    pub previous_folders: Vec<String>,
    pub asides: Vec<(String, PathBuf)>,
    pub placed_folders: Vec<String>,
    #[serde(default)]
    pub overlaid_folders: Vec<(String, PathBuf)>,
}

fn is_cross_device_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        // ERROR_NOT_SAME_DEVICE
        err.raw_os_error() == Some(17)
    }
    #[cfg(not(windows))]
    {
        // EXDEV
        err.raw_os_error() == Some(18)
    }
}

pub(crate) fn is_file_lock_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
        matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33))
            || err.kind() == std::io::ErrorKind::PermissionDenied
    }
    #[cfg(not(windows))]
    {
        err.kind() == std::io::ErrorKind::PermissionDenied
    }
}

#[cfg(windows)]
fn set_writable_file(path: &Path) {
    if let Ok(metadata) = fs::metadata(path) {
        let mut perms = metadata.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(not(windows))]
fn set_writable_file(_path: &Path) {}

#[cfg(windows)]
pub fn set_writable_recursive(path: &Path) {
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                set_writable_recursive(&p);
            } else if let Ok(metadata) = fs::metadata(&p) {
                let mut perms = metadata.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&p, perms);
                }
            }
        }
    }
    if let Ok(metadata) = fs::metadata(path) {
        let mut perms = metadata.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(not(windows))]
pub fn set_writable_recursive(_path: &Path) {}

pub fn remove_dir_all_safe(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }

    let mut last_err = None;
    for attempt in 0..5 {
        set_writable_recursive(path);
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    sleep(Duration::from_millis(25 * (1 << attempt)));
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::Other, "Failed to remove directory after retries")
    }))
}

pub fn move_directory_atomic(source: &Path, dest: &Path) -> std::io::Result<()> {
    set_writable_recursive(source);
    if dest.exists() {
        set_writable_recursive(dest);
    }

    // ~975ms bounded retry budget for transient locks; cross-device breaks immediately.
    const LOCK_BACKOFF_MS: &[u64] = &[25, 50, 100, 150, 250, 400];
    const GENERIC_RETRIES: usize = 3;

    let mut attempt: usize = 0;
    loop {
        match fs::rename(source, dest) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if is_cross_device_error(&e) {
                    // Only cross-device moves copy-and-delete; running this on a lock would partially wipe source.
                    break;
                }
                if is_file_lock_error(&e) {
                    if let Some(&delay_ms) = LOCK_BACKOFF_MS.get(attempt) {
                        attempt += 1;
                        sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                    return Err(e);
                }
                if attempt < GENERIC_RETRIES {
                    attempt += 1;
                    sleep(Duration::from_millis(25 * (1 << (attempt - 1))));
                    continue;
                }
                return Err(e);
            }
        }
    }

    let parent = dest.parent().unwrap_or(dest);
    let tmp_dest = parent.join(format!(".furphy-staging-{}", Uuid::new_v4().simple()));
    if tmp_dest.exists() {
        let _ = remove_dir_all_safe(&tmp_dest);
    }

    if let Err(e) = copy_dir_all(source, &tmp_dest) {
        let _ = remove_dir_all_safe(&tmp_dest);
        return Err(e);
    }

    let mut rename_err = None;
    for i in 0..=LOCK_BACKOFF_MS.len() {
        match fs::rename(&tmp_dest, dest) {
            Ok(()) => {
                rename_err = None;
                break;
            }
            Err(e) => {
                let retryable = is_file_lock_error(&e);
                rename_err = Some(e);
                if retryable {
                    if let Some(&delay_ms) = LOCK_BACKOFF_MS.get(i) {
                        sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                }
                break;
            }
        }
    }

    if let Some(e) = rename_err {
        let _ = remove_dir_all_safe(&tmp_dest);
        return Err(e);
    }

    if let Err(del_err) = remove_dir_all_safe(source) {
        let _ = remove_dir_all_safe(dest);
        return Err(del_err);
    }

    Ok(())
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dest_child = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &dest_child)?;
        } else {
            fs::copy(entry.path(), dest_child)?;
        }
    }
    Ok(())
}

fn normalize_rel_path(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_relative_tree(
    root: &Path,
    current: &Path,
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?
            .to_path_buf();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            dirs.push(rel);
            collect_relative_tree(root, &path, files, dirs)?;
        } else {
            files.push(rel);
        }
    }
    Ok(())
}

fn files_are_byte_identical(a: &Path, b: &Path) -> std::io::Result<bool> {
    let meta_a = fs::metadata(a)?;
    let meta_b = fs::metadata(b)?;
    if meta_a.len() != meta_b.len() {
        return Ok(false);
    }

    let mut fa = fs::File::open(a)?;
    let mut fb = fs::File::open(b)?;
    let mut buf_a = [0u8; 64 * 1024];
    let mut buf_b = [0u8; 64 * 1024];
    loop {
        let na = fa.read(&mut buf_a)?;
        if na == 0 {
            return Ok(true);
        }
        let mut read_b = 0;
        while read_b < na {
            let nb = fb.read(&mut buf_b[read_b..na])?;
            if nb == 0 {
                return Ok(false);
            }
            read_b += nb;
        }
        if buf_a[..na] != buf_b[..na] {
            return Ok(false);
        }
    }
}

fn replace_file_with_retries(src: &Path, dst: &Path) -> std::io::Result<()> {
    if dst.is_dir() {
        remove_dir_all_safe(dst)?;
    }
    if dst.exists() {
        set_writable_file(dst);
    }

    let parent = dst.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Destination file has no parent")
    })?;
    fs::create_dir_all(parent)?;

    let tmp_path = parent.join(format!(".furphy-tmp-{}", Uuid::new_v4().simple()));
    if let Err(e) = fs::copy(src, &tmp_path) {
        set_writable_file(&tmp_path);
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    // fs::copy preserves FILE_ATTRIBUTE_READONLY on Windows, which would block error cleanup.
    set_writable_file(&tmp_path);

    const FILE_LOCK_BACKOFF_MS: &[u64] = &[20, 40, 80, 160];
    let mut attempt = 0;
    loop {
        match fs::rename(&tmp_path, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if is_file_lock_error(&e) {
                    if let Some(&delay_ms) = FILE_LOCK_BACKOFF_MS.get(attempt) {
                        attempt += 1;
                        set_writable_file(dst);
                        sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                }
                set_writable_file(&tmp_path);
                let _ = fs::remove_file(&tmp_path);
                return Err(e);
            }
        }
    }
}

fn remove_file_with_retries(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    set_writable_file(path);

    const FILE_LOCK_BACKOFF_MS: &[u64] = &[20, 40, 80, 160];
    let mut attempt = 0;
    loop {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if is_file_lock_error(&e) {
                    if let Some(&delay_ms) = FILE_LOCK_BACKOFF_MS.get(attempt) {
                        attempt += 1;
                        set_writable_file(path);
                        sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                }
                return Err(e);
            }
        }
    }
}

fn remove_empty_dir_with_retries(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    set_writable_file(path);

    const DIR_LOCK_BACKOFF_MS: &[u64] = &[20, 40, 80, 160];
    let mut attempt = 0;
    loop {
        match fs::remove_dir(path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if is_file_lock_error(&e) {
                    if let Some(&delay_ms) = DIR_LOCK_BACKOFF_MS.get(attempt) {
                        attempt += 1;
                        set_writable_file(path);
                        sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                }
                return Err(e);
            }
        }
    }
}

/// Overlays `staged_dir` into `dest_dir` without touching byte-identical files,
/// so read-locked unchanged media (e.g. `.ttf`/`.blp`/`.ogg` held by WoW) succeeds.
fn apply_inplace_overlay(staged_dir: &Path, dest_dir: &Path, folder_label: &str) -> Result<(), String> {
    let mut staged_files = Vec::new();
    let mut staged_dirs = Vec::new();
    collect_relative_tree(staged_dir, staged_dir, &mut staged_files, &mut staged_dirs)
        .map_err(|e| format!("Failed scanning staged folder '{}': {}", folder_label, e))?;

    staged_files.sort();
    staged_dirs.sort();

    let mut staged_files_lower: HashSet<String> = HashSet::with_capacity(staged_files.len());
    let mut staged_dirs_lower: HashSet<String> = HashSet::with_capacity(staged_dirs.len());
    for d in &staged_dirs {
        staged_dirs_lower.insert(normalize_rel_path(d).to_ascii_lowercase());
    }
    for f in &staged_files {
        staged_files_lower.insert(normalize_rel_path(f).to_ascii_lowercase());
        let mut cur = f.parent();
        while let Some(p) = cur {
            if p.as_os_str().is_empty() {
                break;
            }
            staged_dirs_lower.insert(normalize_rel_path(p).to_ascii_lowercase());
            cur = p.parent();
        }
    }

    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed preparing folder '{}': {}", folder_label, e))?;

    for rel_dir in &staged_dirs {
        let target_dir = dest_dir.join(rel_dir);
        if target_dir.is_file() {
            let display_rel = format!("{}/{}", folder_label, normalize_rel_path(rel_dir));
            remove_file_with_retries(&target_dir)
                .map_err(|e| format!("Could not replace locked file '{}' with directory: {}", display_rel, e))?;
        }
        fs::create_dir_all(&target_dir)
            .map_err(|e| format!("Failed creating directory '{}/{}': {}", folder_label, normalize_rel_path(rel_dir), e))?;
    }

    for rel_file in &staged_files {
        let src_file = staged_dir.join(rel_file);
        let dst_file = dest_dir.join(rel_file);
        let display_rel = format!("{}/{}", folder_label, normalize_rel_path(rel_file));

        if dst_file.is_file() {
            match files_are_byte_identical(&src_file, &dst_file) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    return Err(format!("Could not read locked file '{}': {}", display_rel, e));
                }
            }
        }

        replace_file_with_retries(&src_file, &dst_file)
            .map_err(|e| format!("Could not update locked file '{}': {}", display_rel, e))?;
    }

    let mut dest_files = Vec::new();
    let mut dest_dirs = Vec::new();
    collect_relative_tree(dest_dir, dest_dir, &mut dest_files, &mut dest_dirs)
        .map_err(|e| format!("Failed scanning live folder '{}': {}", folder_label, e))?;

    for rel_file in &dest_files {
        let norm_lower = normalize_rel_path(rel_file).to_ascii_lowercase();
        if !staged_files_lower.contains(&norm_lower) {
            let target = dest_dir.join(rel_file);
            let display_rel = format!("{}/{}", folder_label, normalize_rel_path(rel_file));
            remove_file_with_retries(&target)
                .map_err(|e| format!("Could not remove obsolete locked file '{}': {}", display_rel, e))?;
        }
    }

    // Remove deepest obsolete subdirectories first so children are empty before parents.
    dest_dirs.sort_by(|a, b| b.components().count().cmp(&a.components().count()).then_with(|| a.cmp(b)));
    for rel_dir in &dest_dirs {
        let norm_lower = normalize_rel_path(rel_dir).to_ascii_lowercase();
        if !staged_dirs_lower.contains(&norm_lower) {
            let target = dest_dir.join(rel_dir);
            let display_rel = format!("{}/{}", folder_label, normalize_rel_path(rel_dir));
            remove_empty_dir_with_retries(&target)
                .map_err(|e| format!("Could not remove obsolete directory '{}': {}", display_rel, e))?;
        }
    }

    Ok(())
}

fn restore_overlaid_folder(dest_dir: &Path, backup_dir: &Path, folder_label: &str) -> Result<(), String> {
    if !backup_dir.exists() {
        return Ok(());
    }
    let res = if dest_dir.exists() {
        apply_inplace_overlay(backup_dir, dest_dir, folder_label)
    } else {
        move_directory_atomic(backup_dir, dest_dir).map_err(|e| e.to_string())
    };
    if res.is_ok() && backup_dir.exists() {
        let _ = remove_dir_all_safe(backup_dir);
    }
    res
}

fn write_journal_file(journal_path: &Path, journal: &SwapTransactionJournal) {
    if let Ok(json) = serde_json::to_string(journal) {
        let _ = fs::write(journal_path, json);
    }
}

/// Rolls back uncommitted journal entries, deleting `journal_path` only once every entry
/// finishes cleanly; unrestored entries remain in the journal and their asides are returned.
fn reconcile_journal_rollback(
    addons_path: &Path,
    journal_path: &Path,
    journal: &mut SwapTransactionJournal,
    log_recovery: bool,
) -> Vec<PathBuf> {
    let mut remaining_placed = Vec::new();
    for placed in &journal.placed_folders {
        let placed_path = addons_path.join(placed);
        if placed_path.exists() {
            match remove_dir_all_safe(&placed_path) {
                Ok(()) => {
                    if log_recovery {
                        append_app_log(
                            "WARN",
                            &format!(
                                "Cleaned uncommitted placed folder '{}' from transaction '{}'",
                                placed, journal.tx_id
                            ),
                        );
                    }
                }
                Err(e) => {
                    append_app_log(
                        "ERROR",
                        &format!(
                            "Could not remove uncommitted placed folder '{}' during rollback of '{}': {}",
                            placed, journal.tx_id, e
                        ),
                    );
                    remaining_placed.push(placed.clone());
                }
            }
        }
    }

    let mut remaining_asides = Vec::new();
    for (orig_name, aside_path) in &journal.asides {
        if !aside_path.exists() {
            continue;
        }
        let orig_path = addons_path.join(orig_name);
        if orig_path.exists() {
            if let Err(e) = remove_dir_all_safe(&orig_path) {
                append_app_log(
                    "ERROR",
                    &format!(
                        "Could not clear folder '{}' before restoring aside '{}' for transaction '{}': {}",
                        orig_name,
                        aside_path.display(),
                        journal.tx_id,
                        e
                    ),
                );
                remaining_asides.push((orig_name.clone(), aside_path.clone()));
                continue;
            }
        }
        match move_directory_atomic(aside_path, &orig_path) {
            Ok(()) => {
                if log_recovery {
                    append_app_log(
                        "WARN",
                        &format!(
                            "Restored folder '{}' from interrupted swap transaction '{}'",
                            orig_name, journal.tx_id
                        ),
                    );
                }
            }
            Err(e) => {
                append_app_log(
                    "ERROR",
                    &format!(
                        "Could not restore folder '{}' from aside '{}' for transaction '{}': {}",
                        orig_name,
                        aside_path.display(),
                        journal.tx_id,
                        e
                    ),
                );
                remaining_asides.push((orig_name.clone(), aside_path.clone()));
            }
        }
    }

    let mut remaining_overlaid = Vec::new();
    for (orig_name, aside_path) in &journal.overlaid_folders {
        if !aside_path.exists() {
            continue;
        }
        let orig_path = addons_path.join(orig_name);
        match restore_overlaid_folder(&orig_path, aside_path, orig_name) {
            Ok(()) => {
                if log_recovery {
                    append_app_log(
                        "WARN",
                        &format!(
                            "Restored overlaid folder '{}' from interrupted swap transaction '{}'",
                            orig_name, journal.tx_id
                        ),
                    );
                }
            }
            Err(e) => {
                append_app_log(
                    "ERROR",
                    &format!(
                        "Rollback restore warning for overlaid folder '{}' in transaction '{}': {}",
                        orig_name, journal.tx_id, e
                    ),
                );
                remaining_overlaid.push((orig_name.clone(), aside_path.clone()));
            }
        }
    }

    journal.placed_folders = remaining_placed;
    journal.asides = remaining_asides;
    journal.overlaid_folders = remaining_overlaid;

    let mut retained_asides = Vec::new();
    for (_, aside) in &journal.asides {
        retained_asides.push(aside.clone());
    }
    for (_, aside) in &journal.overlaid_folders {
        retained_asides.push(aside.clone());
    }

    if journal.placed_folders.is_empty()
        && journal.asides.is_empty()
        && journal.overlaid_folders.is_empty()
    {
        let _ = fs::remove_file(journal_path);
    } else {
        write_journal_file(journal_path, journal);
    }

    retained_asides
}

pub fn restore_interrupted_folder_swaps(addons_path: &Path) {
    if !addons_path.exists() {
        return;
    }

    let entries = match fs::read_dir(addons_path) {
        Ok(e) => e,
        Err(_) => return,
    };

    let mut journal_files = Vec::new();
    let mut dir_entries = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();

        if path.is_file() && name.starts_with(".furphy-swap-tx-") && name.ends_with(".journal") {
            journal_files.push(path);
        } else if path.is_dir() {
            dir_entries.push((path, name, entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH)));
        }
    }

    let mut retained_asides: HashSet<PathBuf> = HashSet::new();
    let mut retained_aside_names: HashSet<String> = HashSet::new();
    let mut unread_tx_prefixes: Vec<String> = Vec::new();

    for journal_path in journal_files {
        match fs::read_to_string(&journal_path) {
            Ok(content) => match serde_json::from_str::<SwapTransactionJournal>(&content) {
                Ok(mut journal) => {
                    for aside in reconcile_journal_rollback(addons_path, &journal_path, &mut journal, true) {
                        if let Some(fname) = aside.file_name() {
                            retained_aside_names.insert(fname.to_string_lossy().to_ascii_lowercase());
                        }
                        retained_asides.insert(aside);
                    }
                }
                Err(_) => {
                    let _ = fs::remove_file(&journal_path);
                }
            },
            Err(_) => {
                if let Some(tx_id) = journal_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_prefix(".furphy-swap-tx-"))
                    .and_then(|n| n.strip_suffix(".journal"))
                {
                    let prefix: String = tx_id.chars().take(8).collect();
                    if !prefix.is_empty() {
                        unread_tx_prefixes.push(format!(".furphy-old-{}", prefix.to_ascii_lowercase()));
                    }
                }
            }
        }
    }

    let mut asides: std::collections::HashMap<String, Vec<(PathBuf, std::time::SystemTime)>> =
        std::collections::HashMap::new();

    for (path, name, mtime) in dir_entries {
        if !path.exists() {
            continue;
        }
        let lower_name = name.to_ascii_lowercase();
        if retained_asides.contains(&path)
            || retained_aside_names.contains(&lower_name)
            || unread_tx_prefixes.iter().any(|suffix| lower_name.ends_with(suffix))
        {
            continue;
        }
        if name.starts_with(".furphy-staging-") || name.starts_with(".staging-") {
            if remove_dir_all_safe(&path).is_ok() {
                append_app_log("INFO", &format!("Removed interrupted staging folder '{}'", name));
            }
        } else if let Some(pos) = name.find(".furphy-old-") {
            let original_name = name[..pos].to_string();
            asides.entry(original_name).or_default().push((path, mtime));
        } else if let Some(pos) = name.find(".furphy-aside-") {
            let original_name = name[..pos].to_string();
            asides.entry(original_name).or_default().push((path, mtime));
        } else if let Some(pos) = name.find(".aside") {
            let original_name = name[..pos].to_string();
            asides.entry(original_name).or_default().push((path, mtime));
        }
    }

    for (original_name, mut aside_list) in asides {
        let original_path = addons_path.join(&original_name);
        aside_list.sort_by(|a, b| b.1.cmp(&a.1));

        if !original_path.exists() {
            if let Some((freshest, _)) = aside_list.first() {
                if freshest.exists() && move_directory_atomic(freshest, &original_path).is_ok() {
                    append_app_log(
                        "WARN",
                        &format!("Restored folder '{}' from interrupted earlier update", original_name),
                    );
                }
            }
            for (older, _) in aside_list.iter().skip(1) {
                if older.exists() {
                    let _ = remove_dir_all_safe(older);
                }
            }
        } else {
            for (aside, _) in aside_list {
                if aside.exists() && remove_dir_all_safe(&aside).is_ok() {
                    append_app_log("INFO", &format!("Removed leftover aside '{}'", aside.display()));
                }
            }
        }
    }
}

pub fn execute_atomic_swap(
    addons_path: &Path,
    staged_extract_dir: &Path,
    candidate_folders: &[String],
    previous_folders: &[String],
    protected_folders: &HashSet<String>,
) -> Result<Vec<String>, String> {
    restore_interrupted_folder_swaps(addons_path);

    let tx_id = Uuid::new_v4().simple().to_string();
    let journal_path = addons_path.join(format!(".furphy-swap-tx-{}.journal", tx_id));

    let mut journal = SwapTransactionJournal {
        tx_id: tx_id.clone(),
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        candidate_folders: candidate_folders.to_vec(),
        previous_folders: previous_folders.to_vec(),
        asides: Vec::new(),
        placed_folders: Vec::new(),
        overlaid_folders: Vec::new(),
    };
    let mut overlaid_set: HashSet<String> = HashSet::new();

    write_journal_file(&journal_path, &journal);

    // Phase 1: move unlocked folders aside; snapshot locked folders for safe in-place overlay.
    for folder_name in candidate_folders {
        let dest_path = addons_path.join(folder_name);
        if dest_path.exists() {
            let aside_path = addons_path.join(format!("{}.furphy-old-{}", folder_name, &tx_id[..8]));
            if aside_path.exists() {
                let _ = remove_dir_all_safe(&aside_path);
            }

            match move_directory_atomic(&dest_path, &aside_path) {
                Ok(()) => {
                    journal.asides.push((folder_name.clone(), aside_path));
                    write_journal_file(&journal_path, &journal);
                }
                Err(e) if is_file_lock_error(&e) => {
                    append_app_log(
                        "INFO",
                        &format!(
                            "Folder '{}' has an open file handle ({}); falling back to transactional in-place overlay",
                            folder_name, e
                        ),
                    );
                    if let Err(copy_err) = copy_dir_all(&dest_path, &aside_path) {
                        let _ = remove_dir_all_safe(&aside_path);
                        for (_orig_name, backup_aside) in journal.overlaid_folders.drain(..) {
                            let _ = remove_dir_all_safe(&backup_aside);
                        }
                        reconcile_journal_rollback(addons_path, &journal_path, &mut journal, false);
                        return Err(format!(
                            "Failed to snapshot locked folder '{}' before update: {}",
                            folder_name, copy_err
                        ));
                    }
                    overlaid_set.insert(folder_name.clone());
                    journal.overlaid_folders.push((folder_name.clone(), aside_path));
                    write_journal_file(&journal_path, &journal);
                }
                Err(e) => {
                    append_app_log("ERROR", &format!("Failed to rename folder '{}' aside: {}", folder_name, e));

                    for (_orig_name, backup_aside) in journal.overlaid_folders.drain(..) {
                        let _ = remove_dir_all_safe(&backup_aside);
                    }
                    reconcile_journal_rollback(addons_path, &journal_path, &mut journal, false);

                    return Err(format!("Failed to rename folder '{}' aside: {}", folder_name, e));
                }
            }
        }
    }

    // Phase 2: place unlocked candidate folders or apply transactional overlay for locked ones.
    let mut placement_failed = None;
    for folder_name in candidate_folders {
        let source_path = staged_extract_dir.join(folder_name);
        let dest_path = addons_path.join(folder_name);

        if !source_path.exists() {
            placement_failed = Some((folder_name.clone(), format!("Source folder '{}' does not exist in staging", folder_name)));
            break;
        }

        if overlaid_set.contains(folder_name) {
            if let Err(e) = apply_inplace_overlay(&source_path, &dest_path, folder_name) {
                placement_failed = Some((folder_name.clone(), e));
                break;
            }
        } else {
            if let Err(e) = move_directory_atomic(&source_path, &dest_path) {
                placement_failed = Some((folder_name.clone(), format!("Failed to place folder '{}': {}", folder_name, e)));
                break;
            }
            journal.placed_folders.push(folder_name.clone());
            write_journal_file(&journal_path, &journal);
        }
    }

    if let Some((failed_folder, err_msg)) = placement_failed {
        append_app_log("ERROR", &err_msg);

        let retained = reconcile_journal_rollback(addons_path, &journal_path, &mut journal, false);
        if !retained.is_empty() || journal_path.exists() {
            return Err(format!(
                "Failed to install folder '{}' ({}); rollback deferred for locked files and will retry automatically",
                failed_folder, err_msg
            ));
        }

        return Err(format!(
            "Failed to install folder '{}' ({}), so no folder of this addon was changed",
            failed_folder, err_msg
        ));
    }

    // Phase 3: commit by deleting all aside copies and removing the transaction journal.
    for (_orig_name, aside) in &journal.asides {
        let _ = remove_dir_all_safe(aside);
    }
    for (_orig_name, backup_aside) in &journal.overlaid_folders {
        let _ = remove_dir_all_safe(backup_aside);
    }
    let _ = fs::remove_file(&journal_path);

    // Phase 4: remove stale folders not in candidates and not protected by another addon.
    for old_folder in previous_folders {
        if !candidate_folders.iter().any(|c| c.eq_ignore_ascii_case(old_folder)) {
            let lower_old = old_folder.to_ascii_lowercase();
            if protected_folders.contains(&lower_old) {
                append_app_log(
                    "INFO",
                    &format!(
                        "Kept folder '{}' - no longer part of addon but still tracked by another addon",
                        old_folder
                    ),
                );
                continue;
            }

            let old_path = addons_path.join(old_folder);
            if old_path.exists() {
                let _ = remove_dir_all_safe(&old_path);
                append_app_log("INFO", &format!("Removed stale folder '{}'", old_folder));
            }
        }
    }

    Ok(candidate_folders.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_atomic_swap_and_stale_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let staging_dir = temp.path().join("staging");
        fs::create_dir_all(&addons_dir).unwrap();
        fs::create_dir_all(&staging_dir).unwrap();

        // Previous folder in AddOns
        let old_folder = addons_dir.join("MyAddon");
        fs::create_dir_all(&old_folder).unwrap();
        fs::write(old_folder.join("old.lua"), b"old content").unwrap();

        // Stale folder to be deleted
        let stale_folder = addons_dir.join("MyAddon_OldSub");
        fs::create_dir_all(&stale_folder).unwrap();
        fs::write(stale_folder.join("stale.lua"), b"stale").unwrap();

        // New folder in staging
        let new_folder = staging_dir.join("MyAddon");
        fs::create_dir_all(&new_folder).unwrap();
        fs::write(new_folder.join("new.lua"), b"new content").unwrap();

        let candidates = vec!["MyAddon".to_string()];
        let previous = vec!["MyAddon".to_string(), "MyAddon_OldSub".to_string()];
        let protected = HashSet::new();

        let installed = execute_atomic_swap(
            &addons_dir,
            &staging_dir,
            &candidates,
            &previous,
            &protected,
        )
        .unwrap();

        assert_eq!(installed, vec!["MyAddon".to_string()]);
        assert!(addons_dir.join("MyAddon").join("new.lua").exists());
        assert!(!addons_dir.join("MyAddon").join("old.lua").exists());
        assert!(!addons_dir.join("MyAddon_OldSub").exists(), "Stale folder should be removed");
    }

    #[test]
    fn test_interrupted_swap_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        fs::create_dir_all(&addons_dir).unwrap();

        // Simulate interrupted swap where aside exists but original was deleted
        let aside = addons_dir.join("RecoverMe.furphy-old-1234abcd");
        fs::create_dir_all(&aside).unwrap();
        fs::write(aside.join("file.lua"), b"recovered").unwrap();

        restore_interrupted_folder_swaps(&addons_dir);

        let restored = addons_dir.join("RecoverMe");
        assert!(restored.exists(), "Original folder should be restored from aside!");
        assert!(restored.join("file.lua").exists());
        assert!(!aside.exists());
    }

    #[test]
    fn test_interrupted_swap_with_partial_placed_folder() {
        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        fs::create_dir_all(&addons_dir).unwrap();

        let aside = addons_dir.join("CrashAddon.furphy-old-99999999");
        fs::create_dir_all(&aside).unwrap();
        fs::write(aside.join("original.lua"), b"original code").unwrap();

        let partial = addons_dir.join("CrashAddon");
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("corrupt.lua"), b"partial code").unwrap();

        let journal = SwapTransactionJournal {
            tx_id: "test-tx".to_string(),
            created_at_utc: chrono::Utc::now().to_rfc3339(),
            candidate_folders: vec!["CrashAddon".to_string(), "MissingSecond".to_string()],
            previous_folders: vec!["CrashAddon".to_string()],
            asides: vec![("CrashAddon".to_string(), aside.clone())],
            placed_folders: vec!["CrashAddon".to_string()],
            overlaid_folders: Vec::new(),
        };
        let journal_path = addons_dir.join(".furphy-swap-tx-test-tx.journal");
        write_journal_file(&journal_path, &journal);

        restore_interrupted_folder_swaps(&addons_dir);

        assert!(!journal_path.exists(), "Journal should be reconciled and removed");
        let restored = addons_dir.join("CrashAddon");
        assert!(restored.exists());
        assert!(restored.join("original.lua").exists(), "Original files should be restored");
        assert!(!restored.join("corrupt.lua").exists(), "Partial uncommitted files must be removed");
        assert!(!aside.exists());
    }

    #[test]
    fn test_orphaned_aside_and_staging_patterns() {
        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        fs::create_dir_all(&addons_dir).unwrap();

        let staging = addons_dir.join(".furphy-staging-abcd1234");
        fs::create_dir_all(&staging).unwrap();

        let legacy_aside = addons_dir.join("LegacyAddon.aside");
        fs::create_dir_all(&legacy_aside).unwrap();
        fs::write(legacy_aside.join("core.lua"), b"legacy content").unwrap();

        restore_interrupted_folder_swaps(&addons_dir);

        assert!(!staging.exists(), "Interrupted staging folder should be removed");
        assert!(addons_dir.join("LegacyAddon").exists(), "Legacy aside should be restored");
        assert!(addons_dir.join("LegacyAddon").join("core.lua").exists());
        assert!(!legacy_aside.exists());
    }

    #[test]
    fn test_atomic_swap_rollback_on_partial_failure() {
        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let staging_dir = temp.path().join("staging");
        fs::create_dir_all(&addons_dir).unwrap();
        fs::create_dir_all(&staging_dir).unwrap();

        // Addon with 2 subfolders
        let addon_main = addons_dir.join("MultiPack");
        fs::create_dir_all(&addon_main).unwrap();
        fs::write(addon_main.join("main.lua"), b"old main").unwrap();

        let addon_sub = addons_dir.join("MultiPack_Sub");
        fs::create_dir_all(&addon_sub).unwrap();
        fs::write(addon_sub.join("sub.lua"), b"old sub").unwrap();

        // Staging only contains MultiPack, missing MultiPack_Sub (simulating extracted archive defect)
        let staged_main = staging_dir.join("MultiPack");
        fs::create_dir_all(&staged_main).unwrap();
        fs::write(staged_main.join("main.lua"), b"new main").unwrap();

        let candidates = vec!["MultiPack".to_string(), "MultiPack_Sub".to_string()];
        let previous = vec!["MultiPack".to_string(), "MultiPack_Sub".to_string()];
        let protected = HashSet::new();

        let result = execute_atomic_swap(
            &addons_dir,
            &staging_dir,
            &candidates,
            &previous,
            &protected,
        );

        assert!(result.is_err(), "Swap should fail because MultiPack_Sub is missing in staging");
        // Verify original folders in addons_dir were NOT modified or deleted
        assert!(addon_main.join("main.lua").exists());
        let main_content = fs::read_to_string(addon_main.join("main.lua")).unwrap();
        assert_eq!(main_content, "old main", "MultiPack should be rolled back to old version");
        assert!(addon_sub.join("sub.lua").exists(), "MultiPack_Sub should remain intact");
    }

    #[cfg(windows)]
    #[test]
    fn test_move_directory_atomic_preserves_source_on_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("LockedAddon");
        let dst = temp.path().join("LockedAddon.furphy-old-12345678");
        fs::create_dir_all(src.join("Fonts")).unwrap();

        let locked_font = src.join("Fonts").join("ui.ttf");
        fs::write(&locked_font, b"font-bytes-v1").unwrap();
        fs::write(src.join("Core.lua"), b"print('must stay intact')").unwrap();
        fs::write(src.join("LockedAddon.toc"), b"## Title: LockedAddon\n").unwrap();

        // FILE_SHARE_READ (1) mimics Wow.exe keeping a read handle open on a font.
        let _handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&locked_font)
            .unwrap();

        let err = move_directory_atomic(&src, &dst)
            .expect_err("move_directory_atomic must fail when a file inside source is locked");
        assert!(is_file_lock_error(&err), "Expected Windows file lock error, got {:?}", err);

        assert!(!dst.exists(), "Destination must not be created on lock failure");
        assert_eq!(
            fs::read_to_string(src.join("Core.lua")).unwrap(),
            "print('must stay intact')",
            "Unlocked sibling files in source must remain untouched"
        );
        assert_eq!(
            fs::read_to_string(src.join("LockedAddon.toc")).unwrap(),
            "## Title: LockedAddon\n"
        );
        assert_eq!(fs::read(&locked_font).unwrap(), b"font-bytes-v1");
    }

    #[cfg(windows)]
    #[test]
    fn test_atomic_swap_succeeds_with_unchanged_locked_font_via_overlay() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let staging_dir = temp.path().join("staging");
        fs::create_dir_all(addons_dir.join("Details").join("Fonts")).unwrap();
        fs::create_dir_all(staging_dir.join("Details").join("Fonts")).unwrap();

        let font_bytes = b"IDENTICAL_TTF_FONT_PAYLOAD_0123456789";
        let live_font = addons_dir.join("Details").join("Fonts").join("Font.ttf");
        fs::write(&live_font, font_bytes).unwrap();
        fs::write(addons_dir.join("Details").join("Details.toc"), b"## Version: 1.0\n").unwrap();
        fs::write(addons_dir.join("Details").join("Core.lua"), b"print('v1')").unwrap();
        fs::write(addons_dir.join("Details").join("Removed.lua"), b"print('obsolete')").unwrap();

        fs::write(staging_dir.join("Details").join("Fonts").join("Font.ttf"), font_bytes).unwrap();
        fs::write(staging_dir.join("Details").join("Details.toc"), b"## Version: 2.0\n").unwrap();
        fs::write(staging_dir.join("Details").join("Core.lua"), b"print('v2')").unwrap();
        fs::write(staging_dir.join("Details").join("NewModule.lua"), b"print('added')").unwrap();

        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&live_font)
            .unwrap();

        let candidates = vec!["Details".to_string()];
        let previous = vec!["Details".to_string()];
        let installed = execute_atomic_swap(
            &addons_dir,
            &staging_dir,
            &candidates,
            &previous,
            &HashSet::new(),
        )
        .expect("Swap with unchanged locked font must succeed via transactional overlay");

        assert_eq!(installed, vec!["Details".to_string()]);
        assert_eq!(fs::read_to_string(addons_dir.join("Details").join("Details.toc")).unwrap(), "## Version: 2.0\n");
        assert_eq!(fs::read_to_string(addons_dir.join("Details").join("Core.lua")).unwrap(), "print('v2')");
        assert_eq!(fs::read_to_string(addons_dir.join("Details").join("NewModule.lua")).unwrap(), "print('added')");
        assert!(!addons_dir.join("Details").join("Removed.lua").exists(), "Obsolete unlocked file must be removed");
        assert_eq!(fs::read(&live_font).unwrap(), font_bytes);

        // No leftover aside backups or transaction journals after commit.
        let leftovers: Vec<String> = fs::read_dir(&addons_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".furphy-"))
            .collect();
        assert!(leftovers.is_empty(), "Unexpected leftover swap files: {:?}", leftovers);
    }

    #[cfg(windows)]
    #[test]
    fn test_atomic_swap_rolls_back_multifolder_addon_when_changed_font_is_locked() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let staging_dir = temp.path().join("staging");

        let live_main = addons_dir.join("MultiPack");
        let live_sub = addons_dir.join("MultiPack_Sub");
        fs::create_dir_all(live_main.join("Fonts")).unwrap();
        fs::create_dir_all(&live_sub).unwrap();

        let live_font = live_main.join("Fonts").join("Font.ttf");
        fs::write(&live_font, b"OLD_FONT_BYTES_V1").unwrap();
        fs::write(live_main.join("Core.lua"), b"print('old main v1')").unwrap();
        fs::write(live_main.join("KeepOld.lua"), b"print('keep old')").unwrap();
        fs::write(live_sub.join("Sub.lua"), b"print('old sub v1')").unwrap();

        let staged_main = staging_dir.join("MultiPack");
        let staged_sub = staging_dir.join("MultiPack_Sub");
        fs::create_dir_all(staged_main.join("Fonts")).unwrap();
        fs::create_dir_all(&staged_sub).unwrap();

        // Font bytes differ AND the live font is locked -> overlay must fail and roll back everything.
        fs::write(staged_main.join("Fonts").join("Font.ttf"), b"NEW_FONT_BYTES_V2_DIFFERENT").unwrap();
        fs::write(staged_main.join("Core.lua"), b"print('new main v2')").unwrap();
        fs::write(staged_main.join("AddedNew.lua"), b"print('added new')").unwrap();
        fs::write(staged_sub.join("Sub.lua"), b"print('new sub v2')").unwrap();

        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&live_font)
            .unwrap();

        // Put unlocked sub-folder first so rollback must revert BOTH placed and overlaid folders.
        let candidates = vec!["MultiPack_Sub".to_string(), "MultiPack".to_string()];
        let previous = vec!["MultiPack_Sub".to_string(), "MultiPack".to_string()];

        let err = execute_atomic_swap(
            &addons_dir,
            &staging_dir,
            &candidates,
            &previous,
            &HashSet::new(),
        )
        .expect_err("Swap must fail when a changed file is locked");

        assert!(
            err.contains("MultiPack/Fonts/Font.ttf"),
            "Error must name the locked relative path, got: {}",
            err
        );

        assert_eq!(fs::read_to_string(live_main.join("Core.lua")).unwrap(), "print('old main v1')");
        assert_eq!(fs::read_to_string(live_main.join("KeepOld.lua")).unwrap(), "print('keep old')");
        assert!(!live_main.join("AddedNew.lua").exists(), "Added file must be removed on rollback");
        assert_eq!(fs::read(&live_font).unwrap(), b"OLD_FONT_BYTES_V1");
        assert_eq!(fs::read_to_string(live_sub.join("Sub.lua")).unwrap(), "print('old sub v1')");
    }

    #[cfg(windows)]
    #[test]
    fn test_readonly_staged_file_with_locked_target_leaves_no_tmp_and_rolls_back_nested_dirs() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let staging_dir = temp.path().join("staging");

        let live_main = addons_dir.join("RoPack");
        fs::create_dir_all(live_main.join("Fonts")).unwrap();
        let live_font = live_main.join("Fonts").join("Font.ttf");
        fs::write(&live_font, b"V1_FONT").unwrap();
        fs::write(live_main.join("Core.lua"), b"print('v1')").unwrap();

        let staged_main = staging_dir.join("RoPack");
        fs::create_dir_all(staged_main.join("AAA").join("Nested")).unwrap();
        fs::create_dir_all(staged_main.join("Fonts")).unwrap();
        fs::write(staged_main.join("AAA").join("Nested").join("New.lua"), b"print('new nested')").unwrap();
        fs::write(staged_main.join("Core.lua"), b"print('v2')").unwrap();
        let staged_font = staged_main.join("Fonts").join("Font.ttf");
        fs::write(&staged_font, b"V2_FONT_CHANGED").unwrap();

        // Mark staged font read-only so fs::copy propagates FILE_ATTRIBUTE_READONLY onto .furphy-tmp-*.
        let mut perms = fs::metadata(&staged_font).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&staged_font, perms).unwrap();

        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&live_font)
            .unwrap();

        let candidates = vec!["RoPack".to_string()];
        let previous = vec!["RoPack".to_string()];
        let err = execute_atomic_swap(
            &addons_dir,
            &staging_dir,
            &candidates,
            &previous,
            &HashSet::new(),
        )
        .expect_err("Swap must fail when changed target file is locked");
        assert!(err.contains("RoPack/Fonts/Font.ttf"), "Unexpected error: {}", err);

        // No leaked .furphy-tmp-* anywhere under the live folder, and newly-created nested dirs are pruned.
        let mut live_files = Vec::new();
        let mut live_dirs = Vec::new();
        collect_relative_tree(&live_main, &live_main, &mut live_files, &mut live_dirs).unwrap();
        assert!(
            !live_files.iter().any(|p| p.to_string_lossy().contains(".furphy-tmp-")),
            "Leaked temp files found: {:?}",
            live_files
        );
        assert!(!live_main.join("AAA").exists(), "Newly-created nested dirs must be removed on rollback");
        assert_eq!(fs::read_to_string(live_main.join("Core.lua")).unwrap(), "print('v1')");
        assert_eq!(fs::read(&live_font).unwrap(), b"V1_FONT");

        // Ensure staged_font is writable again so tempdir cleanup always succeeds.
        set_writable_file(&staged_font);
    }

    #[cfg(windows)]
    #[test]
    fn test_interrupted_overlaid_recovery_retains_journal_while_locked_then_recovers_on_retry() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let live_dir = addons_dir.join("HalfOverlaid");
        let aside_dir = addons_dir.join("HalfOverlaid.furphy-old-deadbeef");
        fs::create_dir_all(live_dir.join("Fonts")).unwrap();
        fs::create_dir_all(aside_dir.join("Fonts")).unwrap();

        // Simulate crash mid-overlay: Core.lua changed to v2, Extra.lua added, Font.ttf unchanged.
        let live_core = live_dir.join("Core.lua");
        fs::write(&live_core, b"v2 half-applied").unwrap();
        fs::write(live_dir.join("Extra.lua"), b"v2 extra").unwrap();
        fs::write(live_dir.join("Fonts").join("Font.ttf"), b"v1 font").unwrap();

        // Complete v1 backup aside.
        fs::write(aside_dir.join("Core.lua"), b"v1 original").unwrap();
        fs::write(aside_dir.join("Fonts").join("Font.ttf"), b"v1 font").unwrap();

        let journal = SwapTransactionJournal {
            tx_id: "deadbeef0000".to_string(),
            created_at_utc: "2026-11-27T00:00:00Z".to_string(),
            candidate_folders: vec!["HalfOverlaid".to_string()],
            previous_folders: vec!["HalfOverlaid".to_string()],
            asides: Vec::new(),
            placed_folders: Vec::new(),
            overlaid_folders: vec![("HalfOverlaid".to_string(), aside_dir.clone())],
        };
        let journal_path = addons_dir.join(".furphy-swap-tx-deadbeef0000.journal");
        write_journal_file(&journal_path, &journal);

        // Lock live Core.lua so first recovery attempt cannot restore v1 yet.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&live_core)
            .unwrap();

        restore_interrupted_folder_swaps(&addons_dir);

        assert!(journal_path.exists(), "Journal must be retained while recovery is blocked by a lock");
        assert!(aside_dir.exists(), "Backup aside must NOT be deleted as an orphan while journal is retained");
        assert_eq!(fs::read_to_string(aside_dir.join("Core.lua")).unwrap(), "v1 original");

        // Release lock and retry recovery -> must restore v1 completely and clean up journal + aside.
        drop(lock);
        restore_interrupted_folder_swaps(&addons_dir);

        assert!(!journal_path.exists(), "Journal must be deleted after clean recovery");
        assert!(!aside_dir.exists(), "Backup aside must be cleaned up after recovery");
        assert_eq!(fs::read_to_string(&live_core).unwrap(), "v1 original");
        assert!(!live_dir.join("Extra.lua").exists(), "Half-applied extra file must be pruned on recovery");
        assert_eq!(fs::read(live_dir.join("Fonts").join("Font.ttf")).unwrap(), b"v1 font");
    }

    #[cfg(windows)]
    #[test]
    fn test_reconcile_journal_rollback_retains_journal_when_rollback_hits_lock() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let addons_dir = temp.path().join("AddOns");
        let live_dir = addons_dir.join("RollbackLocked");
        let aside_dir = addons_dir.join("RollbackLocked.furphy-old-cafe1234");
        fs::create_dir_all(&live_dir).unwrap();
        fs::create_dir_all(&aside_dir).unwrap();

        let live_core = live_dir.join("Core.lua");
        fs::write(&live_core, b"v2 modified").unwrap();
        fs::write(aside_dir.join("Core.lua"), b"v1 backup").unwrap();

        let journal_path = addons_dir.join(".furphy-swap-tx-cafe12340000.journal");
        let mut journal = SwapTransactionJournal {
            tx_id: "cafe12340000".to_string(),
            created_at_utc: "2026-11-27T00:00:00Z".to_string(),
            candidate_folders: vec!["RollbackLocked".to_string()],
            previous_folders: vec!["RollbackLocked".to_string()],
            asides: Vec::new(),
            placed_folders: Vec::new(),
            overlaid_folders: vec![("RollbackLocked".to_string(), aside_dir.clone())],
        };
        write_journal_file(&journal_path, &journal);

        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&live_core)
            .unwrap();

        let retained = reconcile_journal_rollback(&addons_dir, &journal_path, &mut journal, false);
        assert_eq!(retained, vec![aside_dir.clone()]);
        assert!(journal_path.exists(), "Journal must remain on disk when rollback cannot finish");
        assert!(aside_dir.exists(), "Aside backup must remain on disk when rollback cannot finish");

        drop(lock);
        restore_interrupted_folder_swaps(&addons_dir);
        assert!(!journal_path.exists());
        assert!(!aside_dir.exists());
        assert_eq!(fs::read_to_string(&live_core).unwrap(), "v1 backup");
    }
}
