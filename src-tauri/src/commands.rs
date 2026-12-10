use std::path::Path;

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::models::{CommitFile, CommitInfo, DiffView, FileDiff, GitStatus, OperationState, RepositoryInfo, SyncStatus};
use crate::repository;
use crate::{diff, git, history, status, AppState};

#[tauri::command]
pub async fn open_repository(
    path: String,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> AppResult<RepositoryInfo> {
    let info = repository::open_repository(&path)?;

    {
        let mut repo_path = state.repo_path.lock().unwrap();
        *repo_path = Some(info.path.clone());
    }

    // 开始监听仓库文件变化。监听失败不应阻止仓库打开（例如权限受限的目录）。
    match crate::watcher::start(app, &info.path) {
        Ok(watcher) => {
            let mut slot = state.watcher.lock().unwrap();
            *slot = Some(watcher);
        }
        Err(e) => {
            eprintln!("failed to watch repository {}: {}", info.path, e);
            *state.watcher.lock().unwrap() = None;
        }
    }

    Ok(info)
}

#[tauri::command]
pub async fn close_repository(state: State<'_, AppState>) -> Result<(), String> {
    {
        let mut repo_path = state.repo_path.lock().unwrap();
        *repo_path = None;
    }
    // 关闭仓库时停止文件监听
    *state.watcher.lock().unwrap() = None;
    Ok(())
}

#[tauri::command]
pub async fn get_status(state: State<'_, AppState>) -> AppResult<GitStatus> {
    // Clone the path out of the Mutex guard so the lock is released before
    // the blocking git subprocess runs (avoids holding the lock during I/O).
    let path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    status::get_status(&path)
}

#[tauri::command]
pub async fn get_repo_change_count(path: String) -> AppResult<usize> {
    let status = status::get_status(&path)?;
    let mut seen = std::collections::HashSet::new();
    for file in status.staged.iter().chain(status.unstaged.iter()) {
        seen.insert(file.path.clone());
    }
    Ok(seen.len())
}

#[tauri::command]
pub async fn get_file_diff(
    file_path: String,
    view: DiffView,
    state: State<'_, AppState>,
) -> AppResult<FileDiff> {
    // Clone the path out of the Mutex guard immediately so the lock is
    // released before the blocking git subprocess runs. Previously the lock
    // was held for the entire git diff call, serialising every request.
    let path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    diff::get_file_diff(&path, &file_path, view)
}

/// Get a page of commits from git log.
#[tauri::command]
pub async fn get_commit_log(
    limit: usize,
    offset: usize,
    state: State<'_, AppState>,
) -> AppResult<Vec<CommitInfo>> {
    let path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    history::get_commit_log(&path, limit, offset)
}

/// Get the list of files changed in a commit.
#[tauri::command]
pub async fn get_commit_files(
    hash: String,
    state: State<'_, AppState>,
) -> AppResult<Vec<CommitFile>> {
    let path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    history::get_commit_files(&path, &hash)
}

/// Get the diff for a single file within a commit.
#[tauri::command]
pub async fn get_commit_file_diff(
    hash: String,
    file_path: String,
    old_path: Option<String>,
    state: State<'_, AppState>,
) -> AppResult<FileDiff> {
    let path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    history::get_commit_file_diff(&path, &hash, &file_path, old_path.as_deref())
}

/// 解析要在终端中打开的目标目录：传入路径时校验存在性（文件自动取其父目录），
/// 未传入或为空时回退到当前已打开的仓库根目录。
fn resolve_terminal_dir(
    path: Option<String>,
    state: &State<'_, AppState>,
) -> AppResult<std::path::PathBuf> {
    let target_raw = match path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()) {
        Some(p) => p,
        None => repo_path_of(state)?,
    };
    resolve_existing_dir(&target_raw)
}

fn resolve_existing_dir(target_raw: &str) -> AppResult<std::path::PathBuf> {
    let target = Path::new(target_raw);
    if !target.exists() {
        return Err(AppError::PathNotFound(target_raw.to_string()));
    }
    if target.is_file() {
        Ok(target.parent().unwrap_or(target).to_path_buf())
    } else {
        Ok(target.to_path_buf())
    }
}

/// 在指定目录（未传时为仓库根目录）打开一个新的 Windows PowerShell 窗口。
#[tauri::command]
pub async fn open_terminal(
    path: Option<String>,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let dir_path = resolve_terminal_dir(path, &state)?;

    #[cfg(windows)]
    let cwd = to_native_windows_path(&dir_path.to_string_lossy());
    #[cfg(not(windows))]
    let cwd = dir_path;

    let spawn = |exe: &str| -> std::io::Result<std::process::Child> {
        let mut command = std::process::Command::new(exe);
        command.current_dir(&cwd);

        // 显式重置 stdin/stdout/stderr，让 PowerShell 拥有完整的控制台 I/O，
        // 避免从 Tauri GUI 进程继承到空句柄导致无法输入。
        command
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit());

        // CREATE_NEW_CONSOLE (0x0000_0010)：强制在新窗口中启动，
        // 而不是复用 Tauri 父进程的控制台（开发模式下父进程有控制台）。
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0000_0010);
        }

        command.spawn()
    };

    // 优先使用 PowerShell 7 (pwsh.exe)，未安装时回退到系统自带的 Windows PowerShell 5.1
    match spawn("pwsh.exe") {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            spawn("powershell.exe").map_err(crate::error::AppError::Io)?;
            Ok(())
        }
        Err(e) => Err(crate::error::AppError::Io(e)),
    }
}

/// 动态更新原生窗口标题栏主题（深色 / 浅色 / 跟随系统）
#[tauri::command]
pub async fn set_window_theme(
    theme: String,
    window: tauri::Window,
) -> Result<(), String> {
    let t = match theme.as_str() {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    };
    window.set_theme(t).map_err(|e| e.to_string())
}

/// 撤销单个文件的变更。
///
/// `scope` 控制撤销范围：
/// - `"unstaged"`：丢弃工作区修改（恢复 HEAD 或暂存区版本），适用于 Unstaged 区域的文件
/// - `"staged"`：从暂存区取消暂存（保留工作区修改），适用于 Staged 区域的文件
/// - `"all"`：同时丢弃暂存区 + 工作区修改，彻底恢复到 HEAD
///
/// 该命令会修改文件系统，属于破坏性操作。
#[tauri::command]
pub async fn revert_file(
    file_path: String,
    scope: String,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    let path = Path::new(&repo_path);

    // 先查一下文件当前的真实状态，避免对 untracked 等特殊状态误用 restore。
    let status_line = git::run_git_string(
        path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--", &file_path],
    )?;

    let scope = scope.trim().to_ascii_lowercase();

    let bytes = status_line.as_bytes();
    if bytes.len() < 2 {
        return Err(AppError::GitCommand(format!(
            "文件 {:?} 当前没有可撤销的变更",
            file_path
        )));
    }

    let x = bytes[0] as char; // 暂存区状态位
    let y = bytes[1] as char; // 工作区状态位

    let is_untracked = x == '?' && y == '?';
    let is_conflict = matches!(x, 'U' | 'A' | 'D') && matches!(y, 'U' | 'A' | 'D');

    if is_conflict {
        return Err(AppError::GitCommand(
            "该文件处于合并冲突状态，请手动解决后再重试".to_string(),
        ));
    }

    match scope.as_str() {
        "unstaged" => revert_unstaged(path, &file_path, x, y, is_untracked)?,
        "staged" => revert_staged(path, &file_path, x, y, is_untracked)?,
        "all" => revert_all(path, &file_path, x, y, is_untracked)?,
        _ => {
            return Err(AppError::ParseError(format!(
                "Unknown revert scope: {}",
                scope
            )))
        }
    }

    Ok(())
}

/// 丢弃工作区的修改（恢复到暂存区 / HEAD 版本）。
fn revert_unstaged(
    repo: &Path,
    file_path: &str,
    x: char,
    y: char,
    is_untracked: bool,
) -> AppResult<()> {
    if y == ' ' || y == '?' {
        // 工作区本来就没变化；对于 tracked 文件这是幂等的，
        // 但对 untracked 文件我们不能说"撤销工作区修改"就当没事。
        if is_untracked {
            // untracked 文件的"工作区修改"= 文件本身存在，
            // 用户要撤销 → 直接删掉。
            let full = repo.join(file_path);
            if full.is_file() {
                std::fs::remove_file(&full).map_err(|e| AppError::Io(e))?;
            } else if full.is_dir() {
                // 如果用户把 untracked 目录整个都删掉，Git 不会单独报告里面的文件。
                // 保险起见，按 Git 规范的 -- 语法来走。
                return Err(AppError::GitCommand(
                    "未跟踪目录暂不支持自动撤销，请手动删除".to_string(),
                ));
            }
            return Ok(());
        }
        // tracked 文件但工作区无变化 → 没事做，直接返回
        return Ok(());
    }

    // 有暂存区版本（x != ' '）时，restore 会恢复为暂存区版本，
    // 否则恢复为 HEAD 版本——这正是"丢弃工作区修改"的语义。
    git::run_git(repo, &["restore", "--", file_path])?;

    // restore 只会恢复 tracked 文件，不会删除 untracked；
    // 但 y != '?' 时我们的状态查询不会是 untracked，所以不会走到这里。
    let _ = (x, y); // avoid unused warnings
    Ok(())
}

/// 取消暂存（保留工作区修改不动）。
fn revert_staged(
    repo: &Path,
    file_path: &str,
    x: char,
    _y: char,
    is_untracked: bool,
) -> AppResult<()> {
    if x == ' ' {
        // 暂存区没东西可撤
        return Ok(());
    }

    if is_untracked {
        // 被加进暂存区的未跟踪文件（A 状态，staged 新增）
        // restore --staged 会把它从暂存区移除，但文件仍然留在磁盘。
        git::run_git(repo, &["restore", "--staged", "--", file_path])?;
    } else {
        // modified / deleted 的 staged 修改
        git::run_git(repo, &["restore", "--staged", "--", file_path])?;
    }

    Ok(())
}

/// 彻底丢弃：暂存区 + 工作区都恢复到 HEAD。
fn revert_all(
    repo: &Path,
    file_path: &str,
    x: char,
    y: char,
    is_untracked: bool,
) -> AppResult<()> {
    if is_untracked {
        // 彻底丢弃 untracked → 直接删文件
        let full = repo.join(file_path);
        if full.is_file() {
            std::fs::remove_file(&full).map_err(|e| AppError::Io(e))?;
        }
        return Ok(());
    }

    // 先撤暂存区（如果有），再恢复工作区
    if x != ' ' {
        git::run_git(repo, &["restore", "--staged", "--", file_path])?;
    }
    if y != ' ' {
        git::run_git(repo, &["restore", "--", file_path])?;
    }

    let _ = (x, y);
    Ok(())
}

/// 暂存指定文件（等价于 `git add -- <path>`）。
#[tauri::command]
pub async fn stage_file(
    file_path: String,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };

    git::run_git(Path::new(&repo_path), &["add", "--", &file_path])?;
    Ok(())
}

/// 是否存在未解决的合并冲突条目
fn has_unmerged_changes(repo: &Path) -> AppResult<bool> {
    let out = git::run_git_string(repo, &["status", "--porcelain=v1", "-z"])?;
    let bytes = out.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let x = bytes[i] as char;
        let y = bytes[i + 1] as char;
        if matches!(x, 'D' | 'A' | 'U') && matches!(y, 'D' | 'A' | 'U') {
            return Ok(true);
        }
        // 跳过当前条目：XY + 空格 + 路径 + NUL
        match bytes[i..].iter().position(|b| *b == 0) {
            Some(pos) => i += pos + 1,
            None => break,
        }
    }
    Ok(false)
}

/// 暂存所有变更（含新增与删除），等价于 `git add -A`。
#[tauri::command]
pub async fn stage_all(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请手动解决后再操作".to_string(),
        ));
    }

    git::run_git(path, &["add", "-A"])?;
    Ok(())
}

/// 放弃所有工作区变更：已跟踪文件恢复到暂存区状态，未跟踪文件直接删除。
#[tauri::command]
pub async fn discard_all_unstaged(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请手动解决后再操作".to_string(),
        ));
    }

    // 已跟踪文件：工作区恢复为暂存区内容，不触碰暂存区
    git::run_git(path, &["restore", "--worktree", "--", "."])?;
    // 未跟踪文件/目录：直接清理（遵循 .gitignore）
    git::run_git(path, &["clean", "-fd"])?;
    Ok(())
}

/// 提交暂存区内容，提交信息来自输入框。
#[tauri::command]
pub async fn commit_changes(state: State<'_, AppState>, message: String) -> AppResult<()> {
    let message = message.trim();
    if message.is_empty() {
        return Err(AppError::GitCommand("提交信息不能为空".to_string()));
    }

    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请手动解决后再提交".to_string(),
        ));
    }
    if rebase_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前正在进行 Rebase，请解决冲突后点击上方「继续」，或中止后再操作".to_string(),
        ));
    }

    git::run_git(path, &["commit", "-m", message])?;
    Ok(())
}

/// 读取当前分支与上游远程的领先/落后提交数
fn sync_status_for(path: &Path) -> AppResult<SyncStatus> {
    let branch = git::run_git_string(path, &["rev-parse", "--abbrev-ref", "HEAD"])?
        .trim()
        .to_string();

    // 没有上游分支时上游查询会失败，此时视为未关联远程
    if git::run_git_string(path, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
        .is_err()
    {
        return Ok(SyncStatus {
            branch,
            has_upstream: false,
            ahead: 0,
            behind: 0,
        });
    }

    let ahead = git::run_git_string(path, &["rev-list", "--count", "@{u}..HEAD"])?
        .trim()
        .parse::<usize>()
        .unwrap_or(0);
    let behind = git::run_git_string(path, &["rev-list", "--count", "HEAD..@{u}"])?
        .trim()
        .parse::<usize>()
        .unwrap_or(0);

    Ok(SyncStatus {
        branch,
        has_upstream: true,
        ahead,
        behind,
    })
}

/// 查询当前分支与远程的同步状态
#[tauri::command]
pub async fn get_sync_status(state: State<'_, AppState>) -> AppResult<SyncStatus> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    sync_status_for(Path::new(&repo_path))
}

/// 分支已分叉且无法快进时，给出比 Git 原始 fatal 更明确的提示。
fn diverged_pull_error(sync: &SyncStatus) -> AppError {
    AppError::GitCommand(format!(
        "本地分支与远程分支已分叉（领先 {} 个提交，落后 {} 个提交），无法使用快进方式拉取。\n\
         请先执行 rebase 或 merge 远程分支，或在终端中手动执行 git pull 解决分叉。",
        sync.ahead, sync.behind
    ))
}

/// 同步到远程仓库：落后时先快进拉取，再推送本地提交。
#[tauri::command]
pub async fn sync_changes(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请手动解决后再同步".to_string(),
        ));
    }

    let sync = sync_status_for(path)?;
    if !sync.has_upstream {
        return Err(AppError::GitCommand(
            "当前分支未关联远程分支，无法同步".to_string(),
        ));
    }
    if sync.ahead > 0 && sync.behind > 0 {
        return Err(diverged_pull_error(&sync));
    }

    if sync.behind > 0 {
        // 只做快进合并，避免意外产生合并提交；autostash 自动处理本地未提交修改
        git::run_git(path, &["pull", "--ff-only", "--autostash"])?;
    }
    git::run_git(path, &["push"])?;
    Ok(())
}

/// 拉取远程变更（分叉时自动 rebase，否则快进）
#[tauri::command]
pub async fn pull_changes(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请手动解决后再拉取".to_string(),
        ));
    }

    let sync = sync_status_for(path)?;
    if !sync.has_upstream {
        return Err(AppError::GitCommand(
            "当前分支未关联远程分支，无法拉取".to_string(),
        ));
    }

    // 本地与远程分叉时，用 rebase 将本地提交接到远程最新提交之后
    if sync.ahead > 0 && sync.behind > 0 {
        git::run_git(path, &["pull", "--rebase", "--autostash"])?;
    } else {
        git::run_git(path, &["pull", "--ff-only", "--autostash"])?;
    }
    Ok(())
}

/// 获取远程更新（git fetch --all --prune，仅更新远程引用，不合并到本地）
#[tauri::command]
pub async fn fetch_changes(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    git::run_git(path, &["fetch", "--all", "--prune"])?;
    Ok(())
}

/// 新建分支：checkout 为 true 时创建并切换到新分支
#[tauri::command]
pub async fn create_branch(
    state: State<'_, AppState>,
    name: String,
    checkout: bool,
) -> AppResult<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::GitCommand("分支名称不能为空".to_string()));
    }

    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    // 引用名校验，同时拦截 checkout 时的路径歧义
    if git::run_git(path, &["check-ref-format", "--branch", &name]).is_err() {
        return Err(AppError::GitCommand(format!("分支名称不合法：{}", name)));
    }

    let ref_name = format!("refs/heads/{}", name);
    if git::run_git(path, &["show-ref", "--verify", "--quiet", &ref_name]).is_ok() {
        return Err(AppError::GitCommand(format!("分支 {} 已存在", name)));
    }

    if checkout {
        git::run_git(path, &["checkout", "-b", &name])?;
    } else {
        git::run_git(path, &["branch", &name])?;
    }
    Ok(())
}

/// 新建标签：message 非空时创建附注标签，否则创建轻量标签；
/// commit 非空时在指定提交上打标签，否则在当前 HEAD 上打标签。
#[tauri::command]
pub async fn create_tag(
    state: State<'_, AppState>,
    name: String,
    message: Option<String>,
    commit: Option<String>,
) -> AppResult<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::GitCommand("标签名称不能为空".to_string()));
    }

    // 校验可选的 commit hash 格式
    let commit = commit
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    if let Some(ref c) = commit {
        if c.len() > 40 || !c.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(AppError::ParseError(format!("非法的提交哈希：{}", c)));
        }
    }

    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    // 空仓库没有 HEAD，无法打标签
    if git::run_git(path, &["rev-parse", "--verify", "HEAD"]).is_err() {
        return Err(AppError::GitCommand(
            "当前仓库还没有提交，无法创建标签".to_string(),
        ));
    }

    let ref_name = format!("refs/tags/{}", name);
    if git::run_git(path, &["check-ref-format", &ref_name]).is_err() {
        return Err(AppError::GitCommand(format!("标签名称不合法：{}", name)));
    }
    if git::run_git(path, &["show-ref", "--verify", "--quiet", &ref_name]).is_ok() {
        return Err(AppError::GitCommand(format!("标签 {} 已存在", name)));
    }

    let msg = message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    match (msg, commit) {
        (Some(ref m), Some(ref c)) => git::run_git(path, &["tag", "-a", &name, "-m", m, c])?,
        (Some(ref m), None) => git::run_git(path, &["tag", "-a", &name, "-m", m])?,
        (None, Some(ref c)) => git::run_git(path, &["tag", &name, c])?,
        (None, None) => git::run_git(path, &["tag", &name])?,
    }
    Ok(())
}

/// 列出仓库中所有标签（按 creatordate 降序，最新在前）
#[tauri::command]
pub async fn get_tags(state: State<'_, AppState>) -> AppResult<Vec<crate::models::TagEntry>> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    // 格式：name \x1f objecttype \x1f *objectname \x1f objectname \x1f creatordate \x1f subject
    let lines = git::run_git_lines(
        path,
        &[
            "tag",
            "-l",
            "--sort=-creatordate",
            "--format=%(refname:short)\x1f%(objecttype)\x1f%(*objectname)\x1f%(objectname)\x1f%(creatordate:iso8601-strict)\x1f%(subject)",
        ],
    )?;

    let tags = lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let mut parts = line.splitn(6, '\x1f');
            let name = parts.next()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let obj_type = parts.next()?.trim().to_string();
            let deref_hash = parts.next()?.trim().to_string(); // *objectname（附注标签才有值）
            let obj_hash = parts.next()?.trim().to_string();   // objectname
            let date = parts.next()?.trim().to_string();
            let message = parts.next().unwrap_or("").trim().to_string();

            let is_annotated = obj_type == "tag";
            let commit_hash = if is_annotated {
                deref_hash
            } else {
                obj_hash
            };
            let short_hash = commit_hash.chars().take(7).collect::<String>();

            Some(crate::models::TagEntry {
                name,
                commit_hash,
                short_hash,
                is_annotated,
                message,
                date,
            })
        })
        .collect();

    Ok(tags)
}

/// 删除本地标签
#[tauri::command]
pub async fn delete_tag(name: String, state: State<'_, AppState>) -> AppResult<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::GitCommand("标签名称不能为空".to_string()));
    }
    let root = repo_path_of(&state)?;
    git::run_git(Path::new(&root), &["tag", "-d", &name])
}

/// 推送指定标签到远程（origin）
#[tauri::command]
pub async fn push_tag(name: String, state: State<'_, AppState>) -> AppResult<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::GitCommand("标签名称不能为空".to_string()));
    }
    let root = repo_path_of(&state)?;
    let ref_spec = format!("refs/tags/{}", name);
    git::run_git(Path::new(&root), &["push", "origin", &ref_spec])
}

/// 推送本地提交到远程
#[tauri::command]
pub async fn push_changes(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if !sync_status_for(path)?.has_upstream {
        return Err(AppError::GitCommand(
            "当前分支未关联远程分支，无法推送".to_string(),
        ));
    }

    git::run_git(path, &["push"])?;
    Ok(())
}

/// 贮藏当前工作区变更（含未跟踪文件）
#[tauri::command]
pub async fn stash_changes(
    state: State<'_, AppState>,
    message: Option<String>,
) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    // 没有任何变更时拒绝贮藏，避免生成空 stash
    let current = status::get_status(&repo_path)?;
    if current.staged.is_empty() && current.unstaged.is_empty() {
        return Err(AppError::GitCommand("当前没有可贮藏的变更".to_string()));
    }

    let msg = message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    let mut args: Vec<&str> = vec!["stash", "push", "--include-untracked"];
    if let Some(ref m) = msg {
        args.push("-m");
        args.push(m);
    }

    git::run_git(path, &args)?;
    Ok(())
}

/// 只贮藏已暂存的修改（git stash push --staged [-- <paths>]）
#[tauri::command]
pub async fn stash_staged_only(
    state: State<'_, AppState>,
    message: Option<String>,
    paths: Option<Vec<String>>,
) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    let msg = message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    let paths_provided = paths.as_ref().map(|v| !v.is_empty()).unwrap_or(false);

    // 没有暂存变更时拒绝贮藏（pathspec 模式下按筛选后的结果判断）
    let current = status::get_status(&repo_path)?;
    let has_staged = if paths_provided {
        current.staged.iter().any(|f| paths.as_ref().unwrap().contains(&f.path))
    } else {
        !current.staged.is_empty()
    };
    if !has_staged {
        return Err(AppError::GitCommand("当前没有可贮藏的暂存变更".to_string()));
    }

    let mut args: Vec<String> = vec!["stash".to_string(), "push".to_string(), "--staged".to_string()];
    if let Some(ref m) = msg {
        args.push("-m".to_string());
        args.push(m.clone());
    }
    if let Some(ref ps) = paths {
        if !ps.is_empty() {
            args.push("--".to_string());
            for p in ps {
                args.push(p.clone());
            }
        }
    }

    let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    git::run_git(path, &args_ref)?;
    Ok(())
}

/// 贮藏工作区修改，保留暂存区（git stash push --keep-index [-- <paths>]）
#[tauri::command]
pub async fn stash_keep_index(
    state: State<'_, AppState>,
    message: Option<String>,
    paths: Option<Vec<String>>,
) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    let msg = message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    let paths_provided = paths.as_ref().map(|v| !v.is_empty()).unwrap_or(false);

    // 没有未暂存变更时拒绝贮藏
    let current = status::get_status(&repo_path)?;
    let has_unstaged = if paths_provided {
        current.unstaged.iter().any(|f| paths.as_ref().unwrap().contains(&f.path))
    } else {
        !current.unstaged.is_empty()
    };
    if !has_unstaged {
        return Err(AppError::GitCommand("当前没有可贮藏的工作区变更".to_string()));
    }

    let mut args: Vec<String> = vec![
        "stash".to_string(),
        "push".to_string(),
        "--keep-index".to_string(),
        "--include-untracked".to_string(),
    ];
    if let Some(ref m) = msg {
        args.push("-m".to_string());
        args.push(m.clone());
    }
    if let Some(ref ps) = paths {
        if !ps.is_empty() {
            args.push("--".to_string());
            for p in ps {
                args.push(p.clone());
            }
        }
    }

    let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    git::run_git(path, &args_ref)?;
    Ok(())
}

/// 列出当前仓库的所有贮藏记录（最新的在最前）
#[tauri::command]
pub async fn get_stash_list(state: State<'_, AppState>) -> AppResult<Vec<crate::models::StashEntry>> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    let lines = git::run_git_lines(path, &["stash", "list", "--format=%gd%x1f%gs%x1f%cr"])?;
    Ok(lines
        .into_iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let mut parts = line.split('\x1f');
            let ref_name = parts.next()?.trim().to_string();
            if ref_name.is_empty() {
                return None;
            }
            Some(crate::models::StashEntry {
                index,
                ref_name,
                message: parts.next().unwrap_or("").to_string(),
                date: parts.next().unwrap_or("").to_string(),
            })
        })
        .collect())
}

/// 恢复指定序号的贮藏（pop），成功后该记录从列表中移除
#[tauri::command]
pub async fn pop_stash(state: State<'_, AppState>, index: usize) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);
    let ref_name = format!("stash@{{{}}}", index);
    git::run_git(path, &["stash", "pop", &ref_name])
}

/// 应用指定序号的贮藏（apply），不删除记录
#[tauri::command]
pub async fn apply_stash(state: State<'_, AppState>, index: usize) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);
    let ref_name = format!("stash@{{{}}}", index);
    git::run_git(path, &["stash", "apply", &ref_name])
}

/// 删除指定序号的贮藏记录（不应用到工作区）
#[tauri::command]
pub async fn drop_stash(state: State<'_, AppState>, index: usize) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);
    let ref_name = format!("stash@{{{}}}", index);
    git::run_git(path, &["stash", "drop", &ref_name])
}

/// 清空全部贮藏记录
#[tauri::command]
pub async fn clear_stashes(state: State<'_, AppState>) -> AppResult<()> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);
    git::run_git(path, &["stash", "clear"])
}

/// 在外部编辑器中打开项目目录或文件（默认 VS Code：code）
#[tauri::command]
pub async fn open_in_editor(path: String, editor: Option<String>) -> AppResult<()> {
    let target = Path::new(&path);
    if !target.exists() {
        return Err(AppError::PathNotFound(path.clone()));
    }

    let editor = editor
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "code".to_string());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        // 直接通过 cmd /C 启动编辑器，不使用 start，避免额外弹出控制台/PowerShell 窗口
        std::process::Command::new("cmd")
            .arg("/C")
            .arg(&editor)
            .arg(&path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| AppError::GitCommand(format!("启动编辑器失败（{}）：{}", editor, e)))?;
    }

    #[cfg(not(windows))]
    {
        std::process::Command::new(&editor)
            .arg(&path)
            .spawn()
            .map_err(|e| AppError::GitCommand(format!("启动编辑器失败（{}）：{}", editor, e)))?;
    }

    Ok(())
}

/// Windows 的 explorer.exe 不认正斜杠路径：传入 `D:/foo/bar` 时不会打开目标目录，
/// 而是错误地打开「文档」。git 返回的仓库根路径恰好是 `D:/foo/bar` 形式，
/// 因此交给系统 Shell 前统一转成反斜杠的原生路径。
#[cfg(windows)]
fn to_native_windows_path(path: &str) -> String {
    let mut normalized = path.replace('/', "\\");
    // 去掉末尾多余的分隔符，但保留盘符根目录（如 `C:\`）
    while normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }
    normalized
}

/// 按指定方式打开项目或文件：editor（默认编辑器）/ explorer（资源管理器）/ system（默认应用）
#[tauri::command]
pub async fn open_with_method(
    path: String,
    method: String,
    editor: Option<String>,
) -> AppResult<()> {
    let target = Path::new(&path);
    if !target.exists() {
        return Err(AppError::PathNotFound(path.clone()));
    }

    match method.trim().to_lowercase().as_str() {
        "explorer" => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;

                let native_path = to_native_windows_path(&path);
                let mut cmd = std::process::Command::new("explorer");
                if target.is_file() {
                    // 文件：打开其所在文件夹并选中该文件
                    cmd.raw_arg(format!("/select,\"{}\"", native_path));
                } else {
                    // 文件夹 / 项目：直接打开该文件夹
                    cmd.arg(&native_path);
                }
                cmd.creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| AppError::GitCommand(format!("打开资源管理器失败：{}", e)))?;
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("xdg-open")
                    .arg(if target.is_file() {
                        target.parent().unwrap_or(target)
                    } else {
                        target
                    })
                    .spawn()
                    .map_err(|e| AppError::GitCommand(format!("打开资源管理器失败：{}", e)))?;
            }
            Ok(())
        }
        "system" | "default" => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;

                // 弹出 Windows 的「选择一个应用打开」对话框（文件/文件夹都走系统选择）
                std::process::Command::new("rundll32.exe")
                    .arg("shell32.dll,OpenAs_RunDLL")
                    .arg(to_native_windows_path(&path))
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| {
                        AppError::GitCommand(format!("打开「选择应用」对话框失败：{}", e))
                    })?;
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("xdg-open")
                    .arg(&path)
                    .spawn()
                    .map_err(|e| AppError::GitCommand(format!("用默认应用打开失败：{}", e)))?;
            }
            Ok(())
        }
        _ => open_in_editor(path, editor).await,
    }
}

/// 列出本地与远程分支（远程已 fetch 的引用）
#[tauri::command]
pub async fn get_branches(
    state: State<'_, AppState>,
) -> AppResult<crate::models::BranchList> {
    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    let local = git::run_git_lines(path, &["branch", "--format=%(refname:short)"])?
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();

    let remote = git::run_git_lines(path, &["branch", "-r", "--format=%(refname:short)"])?
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.ends_with("/HEAD"))
        .collect::<Vec<_>>();

    let mut current =
        git::run_git_string(path, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    current = current.trim().to_string();
    if current == "HEAD" {
        current.clear();
    }

    Ok(crate::models::BranchList {
        current,
        local,
        remote,
    })
}

/// 切换分支；远程分支会自动创建同名本地分支并跟踪
#[tauri::command]
pub async fn checkout_branch(
    state: State<'_, AppState>,
    name: String,
    is_remote: bool,
) -> AppResult<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::GitCommand("分支名称不能为空".to_string()));
    }

    let repo_path = {
        let repo_path = state.repo_path.lock().unwrap();
        repo_path
            .as_ref()
            .ok_or(crate::error::AppError::NoRepository)?
            .clone()
    };
    let path = Path::new(&repo_path);

    if is_remote {
        // origin/feature/login → 去掉远程名前缀，得到本地分支名
        let short = match name.split_once('/') {
            Some((_, rest)) if !rest.is_empty() => rest.to_string(),
            _ => return Err(AppError::GitCommand(format!("远程分支名称不合法：{}", name))),
        };

        let local_ref = format!("refs/heads/{}", short);
        if git::run_git(path, &["show-ref", "--verify", "--quiet", &local_ref]).is_ok() {
            // 本地已有同名分支，直接切换
            git::run_git(path, &["checkout", &short])?;
        } else {
            git::run_git(path, &["checkout", "-b", &short, "--track", &name])?;
        }
    } else {
        git::run_git(path, &["checkout", &name])?;
    }
    Ok(())
}

// ── 仓库路径与路径安全辅助 ─────────────────────────────────────────────

fn repo_path_of(state: &State<'_, AppState>) -> AppResult<String> {
    let repo_path = state.repo_path.lock().unwrap();
    repo_path
        .as_ref()
        .ok_or(crate::error::AppError::NoRepository)
        .cloned()
}

/// 把 Git 返回的相对路径安全地拼到仓库根目录下，拒绝绝对路径、盘符前缀与 `..` 穿越。
fn safe_repo_file(root: &str, rel: &str) -> AppResult<std::path::PathBuf> {
    if rel.trim().is_empty() {
        return Err(AppError::ParseError("文件路径不能为空".to_string()));
    }

    for component in Path::new(rel).components() {
        match component {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => {
                return Err(AppError::ParseError(format!("非法的文件路径：{}", rel)));
            }
        }
    }

    Ok(Path::new(root).join(rel))
}

fn validate_branch_name(repo: &Path, name: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(AppError::GitCommand("分支名称不能为空".to_string()));
    }
    if git::run_git(repo, &["check-ref-format", "--branch", name]).is_err() {
        return Err(AppError::GitCommand(format!("分支名称不合法：{}", name)));
    }
    Ok(())
}

// ── 工作区文件编辑 ─────────────────────────────────────────────────────

/// 将编辑后的文本内容写回工作区文件。
#[tauri::command]
pub async fn write_file_content(
    file_path: String,
    content: String,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let full = safe_repo_file(&root, &file_path)?;
    std::fs::write(&full, content).map_err(AppError::Io)
}

// ── 合并冲突可视化解决 ─────────────────────────────────────────────────

/// 读取冲突文件的原始内容（工作区中通常仍带有冲突标记）。
#[tauri::command]
pub async fn get_conflict_file(
    file_path: String,
    state: State<'_, AppState>,
) -> AppResult<String> {
    let root = repo_path_of(&state)?;
    let full = safe_repo_file(&root, &file_path)?;
    std::fs::read_to_string(&full).map_err(AppError::Io)
}

/// 写入解决后的内容，并 `git add` 标记冲突已解决。
#[tauri::command]
pub async fn resolve_conflict(
    file_path: String,
    content: String,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let full = safe_repo_file(&root, &file_path)?;
    std::fs::write(&full, content).map_err(AppError::Io)?;
    git::run_git(Path::new(&root), &["add", "--", &file_path])?;
    Ok(())
}

/// 不修改内容，直接把文件标记为已解决（用户已在外部编辑器处理）。
#[tauri::command]
pub async fn mark_conflict_resolved(
    file_path: String,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    git::run_git(Path::new(&root), &["add", "--", &file_path])?;
    Ok(())
}

// ── 更多分支操作 ──────────────────────────────────────────────────────

/// 删除分支；force 为 true 时使用 `-D`（可删除未合并分支）。
#[tauri::command]
pub async fn delete_branch(
    name: String,
    force: bool,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let name = name.trim().to_string();
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);
    validate_branch_name(path, &name)?;

    let current =
        git::run_git_string(path, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    if current.trim() == name {
        return Err(AppError::GitCommand(
            "不能删除当前所在的分支，请先切换到其他分支".to_string(),
        ));
    }

    let flag = if force { "-D" } else { "-d" };
    git::run_git(path, &["branch", flag, &name])?;
    Ok(())
}

/// 重命名本地分支。
#[tauri::command]
pub async fn rename_branch(
    old_name: String,
    new_name: String,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let old_name = old_name.trim().to_string();
    let new_name = new_name.trim().to_string();
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if old_name.is_empty() {
        return Err(AppError::GitCommand("原分支名称不能为空".to_string()));
    }
    validate_branch_name(path, &new_name)?;
    if old_name == new_name {
        return Ok(());
    }

    let old_ref = format!("refs/heads/{}", old_name);
    if git::run_git(path, &["show-ref", "--verify", "--quiet", &old_ref]).is_err() {
        return Err(AppError::GitCommand(format!("分支 {} 不存在", old_name)));
    }
    let new_ref = format!("refs/heads/{}", new_name);
    if git::run_git(path, &["show-ref", "--verify", "--quiet", &new_ref]).is_ok() {
        return Err(AppError::GitCommand(format!("分支 {} 已存在", new_name)));
    }

    git::run_git(path, &["branch", "-m", &old_name, &new_name])?;
    Ok(())
}

/// 把指定分支合并到当前分支。
#[tauri::command]
pub async fn merge_branch(name: String, state: State<'_, AppState>) -> AppResult<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::GitCommand("分支名称不能为空".to_string()));
    }
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请先解决冲突".to_string(),
        ));
    }

    git::run_git(path, &["merge", "--no-edit", &name])?;
    Ok(())
}

/// 把当前分支 rebase 到指定分支上。
#[tauri::command]
pub async fn rebase_branch(onto: String, state: State<'_, AppState>) -> AppResult<()> {
    let onto = onto.trim().to_string();
    if onto.is_empty() {
        return Err(AppError::GitCommand("目标分支名称不能为空".to_string()));
    }
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请先解决冲突".to_string(),
        ));
    }

    git::run_git(path, &["rebase", &onto])?;
    Ok(())
}

/// 把指定提交 cherry-pick 到当前分支。
#[tauri::command]
pub async fn cherry_pick_commit(hash: String, state: State<'_, AppState>) -> AppResult<()> {
    let hash = hash.trim().to_string();
    if hash.is_empty() || hash.len() > 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::ParseError(format!("非法的提交哈希：{}", hash)));
    }
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请先解决冲突".to_string(),
        ));
    }

    git::run_git(path, &["cherry-pick", &hash])?;
    Ok(())
}

// ── Rebase / Cherry-pick 冲突后继续或中止 ─────────────────────────────

/// 仓库的 `.git` 目录（支持 worktree 返回的绝对 / 相对路径）。
fn repo_git_dir(repo: &Path) -> Option<std::path::PathBuf> {
    let raw = git::run_git_string(repo, &["rev-parse", "--git-dir"]).ok()?;
    let path = std::path::PathBuf::from(raw.trim());
    Some(if path.is_absolute() { path } else { repo.join(path) })
}

fn rebase_in_progress(repo: &Path) -> bool {
    repo_git_dir(repo)
        .map(|dir| dir.join("rebase-merge").exists() || dir.join("rebase-apply").exists())
        .unwrap_or(false)
}

fn cherry_pick_in_progress(repo: &Path) -> bool {
    repo_git_dir(repo)
        .map(|dir| dir.join("CHERRY_PICK_HEAD").exists())
        .unwrap_or(false)
}

fn merge_in_progress(repo: &Path) -> bool {
    repo_git_dir(repo)
        .map(|dir| dir.join("MERGE_HEAD").exists())
        .unwrap_or(false)
}

/// 查询当前仓库是否处于 rebase / cherry-pick 中。
#[tauri::command]
pub async fn get_operation_state(state: State<'_, AppState>) -> AppResult<OperationState> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    let kind = if rebase_in_progress(path) {
        "rebase"
    } else if cherry_pick_in_progress(path) {
        "cherry-pick"
    } else if merge_in_progress(path) {
        "merge"
    } else {
        "none"
    };

    Ok(OperationState {
        in_progress: kind != "none",
        kind: kind.to_string(),
    })
}

fn ensure_no_conflicts_before_continue(path: &Path) -> AppResult<()> {
    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "仍有未解决的冲突，请先解决冲突并暂存所有冲突文件后再继续".to_string(),
        ));
    }
    Ok(())
}

/// 继续 Rebase。使用 core.editor=true 避免无终端环境下弹出编辑器。
#[tauri::command]
pub async fn continue_rebase(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if !rebase_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前没有进行中的 rebase 操作".to_string(),
        ));
    }
    ensure_no_conflicts_before_continue(path)?;

    git::run_git(path, &["-c", "core.editor=true", "rebase", "--continue"])?;
    Ok(())
}

/// 中止 Rebase，回到 rebase 前的状态。
#[tauri::command]
pub async fn abort_rebase(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if !rebase_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前没有进行中的 rebase 操作".to_string(),
        ));
    }

    git::run_git(path, &["rebase", "--abort"])?;
    Ok(())
}

/// 继续 Cherry-pick。使用 core.editor=true 避免无终端环境下弹出编辑器。
#[tauri::command]
pub async fn continue_cherry_pick(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if !cherry_pick_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前没有进行中的 cherry-pick 操作".to_string(),
        ));
    }
    ensure_no_conflicts_before_continue(path)?;

    git::run_git(
        path,
        &["-c", "core.editor=true", "cherry-pick", "--continue"],
    )?;
    Ok(())
}

/// 中止 Cherry-pick，回到操作前的状态。
#[tauri::command]
pub async fn abort_cherry_pick(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if !cherry_pick_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前没有进行中的 cherry-pick 操作".to_string(),
        ));
    }

    git::run_git(path, &["cherry-pick", "--abort"])?;
    Ok(())
}

/// 完成 Merge：冲突全部解决后用默认合并信息生成合并提交。
#[tauri::command]
pub async fn continue_merge(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if !merge_in_progress(path) {
        return Err(AppError::GitCommand("当前没有进行中的合并操作".to_string()));
    }
    ensure_no_conflicts_before_continue(path)?;

    // core.editor=true 避免无终端环境下弹出编辑器，沿用 Git 的默认合并信息
    git::run_git(path, &["-c", "core.editor=true", "commit", "--no-edit"])?;
    Ok(())
}

/// 中止 Merge，恢复到合并前的状态。
#[tauri::command]
pub async fn abort_merge(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if !merge_in_progress(path) {
        return Err(AppError::GitCommand("当前没有进行中的合并操作".to_string()));
    }

    git::run_git(path, &["merge", "--abort"])?;
    Ok(())
}

// ── 提交增强 ──────────────────────────────────────────────────────────

/// 修正上一次提交：message 为空时保留原提交信息（--no-edit）。
#[tauri::command]
pub async fn amend_commit(
    message: Option<String>,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请先解决冲突".to_string(),
        ));
    }
    if rebase_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前正在进行 Rebase，无法 Amend，请先继续或中止 Rebase".to_string(),
        ));
    }
    if git::run_git(path, &["rev-parse", "--verify", "HEAD"]).is_err() {
        return Err(AppError::GitCommand("当前仓库还没有提交".to_string()));
    }

    let msg = message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    match msg {
        Some(m) => git::run_git(path, &["commit", "--amend", "-m", &m])?,
        None => git::run_git(path, &["commit", "--amend", "--no-edit"])?,
    }
    Ok(())
}

/// 撤销上一次提交（soft reset），提交内容保留在暂存区。
#[tauri::command]
pub async fn undo_last_commit(state: State<'_, AppState>) -> AppResult<()> {
    let root = repo_path_of(&state)?;
    let path = Path::new(&root);

    if has_unmerged_changes(path)? {
        return Err(AppError::GitCommand(
            "存在未解决的合并冲突，请先解决冲突".to_string(),
        ));
    }
    if rebase_in_progress(path) {
        return Err(AppError::GitCommand(
            "当前正在进行 Rebase，无法撤销提交，请先继续或中止 Rebase".to_string(),
        ));
    }
    if git::run_git(path, &["rev-parse", "--verify", "HEAD^"]).is_err() {
        return Err(AppError::GitCommand(
            "没有可撤销的提交（当前提交可能是根提交）".to_string(),
        ));
    }

    git::run_git(path, &["reset", "--soft", "HEAD~1"])?;
    Ok(())
}

/// 两个提交之间的文件列表。
#[tauri::command]
pub async fn get_compare_files(
    from_hash: String,
    to_hash: String,
    state: State<'_, AppState>,
) -> AppResult<Vec<CommitFile>> {
    let root = repo_path_of(&state)?;
    history::get_compare_files(Path::new(&root), &from_hash, &to_hash)
}

/// 两个提交之间单个文件的 diff。
#[tauri::command]
pub async fn get_compare_file_diff(
    from_hash: String,
    to_hash: String,
    file_path: String,
    old_path: Option<String>,
    state: State<'_, AppState>,
) -> AppResult<FileDiff> {
    let root = repo_path_of(&state)?;
    history::get_compare_file_diff(
        Path::new(&root),
        &from_hash,
        &to_hash,
        &file_path,
        old_path.as_deref(),
    )
}

#[cfg(test)]
mod operation_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_repo() -> Option<std::path::PathBuf> {
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return None;
        }

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("gitlensy-op-test-{}", unique));
        std::fs::create_dir_all(&dir).ok()?;
        git::run_git(&dir, &["init"]).ok()?;
        Some(dir)
    }

    #[test]
    fn detects_rebase_and_cherry_pick_markers() {
        let Some(dir) = temp_repo() else { return };

        assert!(!rebase_in_progress(&dir));
        assert!(!cherry_pick_in_progress(&dir));

        // rebase-merge / rebase-apply 任一存在即视为 rebase 中
        std::fs::create_dir_all(dir.join(".git").join("rebase-merge"))
            .expect("create rebase marker");
        assert!(rebase_in_progress(&dir));
        std::fs::remove_dir_all(dir.join(".git").join("rebase-merge")).ok();

        std::fs::create_dir_all(dir.join(".git").join("rebase-apply"))
            .expect("create rebase-apply marker");
        assert!(rebase_in_progress(&dir));
        std::fs::remove_dir_all(dir.join(".git").join("rebase-apply")).ok();

        std::fs::write(dir.join(".git").join("CHERRY_PICK_HEAD"), "deadbeef")
            .expect("create cherry-pick marker");
        assert!(cherry_pick_in_progress(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_terminal_target_directory() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("gitlensy-term-test-{}", unique));
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).expect("create test dirs");
        let file = sub.join("sample.txt");
        std::fs::write(&file, "hi").expect("create test file");

        assert_eq!(
            resolve_existing_dir(&sub.to_string_lossy()).expect("dir resolves"),
            sub
        );
        assert_eq!(
            resolve_existing_dir(&file.to_string_lossy()).expect("file resolves to parent"),
            sub
        );
        let missing = dir.join("does-not-exist");
        assert!(matches!(
            resolve_existing_dir(&missing.to_string_lossy()),
            Err(AppError::PathNotFound(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
