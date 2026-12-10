use std::path::Path;
use std::process::{Command, Output};

use crate::error::{AppError, AppResult};

/// 创建一个隐藏控制台窗口的 git Command。
/// Windows GUI 子系统下，子进程默认会短暂弹出黑色控制台；
/// CREATE_NO_WINDOW (0x0800_0000) 标志可彻底抑制该行为。
fn git_command() -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// 把 Git 的 stderr / stdout 合并成一条可展示的错误详情。
fn format_git_failure(args: &[&str], output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();

    let detail = match (stderr.is_empty(), stdout.is_empty()) {
        (false, false) => format!("{}\n{}", stderr, stdout),
        (false, true) => stderr,
        (true, false) => stdout,
        (true, true) => format!("Git 进程退出码：{}", output.status),
    };

    format!("git {} failed:\n{}", args.join(" "), detail)
}

/// 检查 stderr 中是否包含 index.lock 类残留锁文件的典型报错。
/// Git 在锁冲突时会输出：
///   "fatal: Unable to create '.git/index.lock': File exists."
///   "Another git process seems to be running ..."
/// 我们只在真正命中这类文案时才触发清理。
fn is_lock_conflict(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    let lower = text.to_ascii_lowercase();
    lower.contains("index.lock")
        || (lower.contains("lock") && lower.contains("file exists"))
        || lower.contains("another git process seems to be running")
}

/// 尝试删除常见的残留锁文件。
/// 这些锁文件如果是活跃进程持有，Windows 会拒绝删除；
/// 忽略删除错误即可，真正被占用时重试同样会再次失败，不会造成误删。
fn try_cleanup_lock(repo_path: &Path) {
    let git_dir = repo_path.join(".git");
    let lock_candidates = [
        git_dir.join("index.lock"),
        git_dir.join("HEAD.lock"),
        git_dir.join("MERGE_HEAD.lock"),
        git_dir.join("CHERRY_PICK_HEAD.lock"),
        git_dir.join("rebase-apply").join("apply-whitespace.lock"),
        git_dir.join("rebase-merge").join("merge-msg.lock"),
    ];
    for lock in &lock_candidates {
        let _ = std::fs::remove_file(lock);
    }
}

/// 执行一次 git 命令；如果因残留 index.lock 失败，清理后重试一次。
///
/// 返回 Result<Output, io::Error>：io 错误表示子进程根本没启动（如 git 未安装），
/// 这种情况不属于"残留锁"范畴，直接向上传播让调用方决定怎么处理。
fn run_git_with_auto_lock_cleanup(
    repo_path: &Path,
    args: &[&str],
) -> Result<Output, std::io::Error> {
    // 第一次尝试
    let mut output = git_command()
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .current_dir(repo_path)
        .output()?;

    if !output.status.success() && is_lock_conflict(&output.stderr) {
        try_cleanup_lock(repo_path);

        // 重试一次；如果重试的 io 层面失败（几乎不会），返回旧的 output
        if let Ok(retry_output) = git_command()
            .args(["-c", "core.quotePath=false"])
            .args(args)
            .current_dir(repo_path)
            .output()
        {
            output = retry_output;
        }
    }

    Ok(output)
}

/// Run a git command in the specified working directory and return stdout as bytes.
pub fn run_git_bytes<P: AsRef<Path>>(repo_path: P, args: &[&str]) -> AppResult<Vec<u8>> {
    let repo_path = repo_path.as_ref();

    let output = run_git_with_auto_lock_cleanup(repo_path, args).map_err(AppError::Io)?;

    if !output.status.success() {
        return Err(AppError::GitCommand(format_git_failure(args, &output)));
    }

    Ok(output.stdout)
}

/// Run a git command and return stdout as a UTF-8 string.
pub fn run_git_string<P: AsRef<Path>>(repo_path: P, args: &[&str]) -> AppResult<String> {
    let bytes = run_git_bytes(repo_path, args)?;
    String::from_utf8(bytes).map_err(|e| AppError::Encoding(format!("Invalid UTF-8: {}", e)))
}

/// Run a git command and return stdout lines as Vec<String>.
pub fn run_git_lines<P: AsRef<Path>>(repo_path: P, args: &[&str]) -> AppResult<Vec<String>> {
    let output = run_git_string(repo_path, args)?;
    Ok(output.lines().map(|s| s.to_string()).collect())
}

/// Check if a path is inside a valid Git repository.
pub fn is_git_repo<P: AsRef<Path>>(path: P) -> bool {
    let path = path.as_ref();
    if !path.exists() || !path.is_dir() {
        return false;
    }

    git_command()
        .args(["rev-parse", "--git-dir"])
        .current_dir(path)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run a git command, returning Ok(()) on success.
///
/// 失败时把 Git 报错 stderr 连同命令信息一起拼进 AppError::GitCommand。
/// 若因残留 index.lock 导致失败，会自动清理后重试一次。
pub fn run_git<P: AsRef<Path>>(repo_path: P, args: &[&str]) -> AppResult<()> {
    let repo_path = repo_path.as_ref();

    let output = run_git_with_auto_lock_cleanup(repo_path, args).map_err(AppError::Io)?;

    if !output.status.success() {
        return Err(AppError::GitCommand(format_git_failure(args, &output)));
    }

    Ok(())
}

/// Get the root directory of a Git repository.
pub fn get_repo_root<P: AsRef<Path>>(path: P) -> AppResult<String> {
    let output = run_git_string(path, &["rev-parse", "--show-toplevel"])?;
    Ok(output.trim().to_string())
}

/// Get the current branch name, or "HEAD" if detached.
pub fn get_current_branch<P: AsRef<Path>>(path: P) -> AppResult<(String, bool)> {
    let branch = run_git_string(path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = branch.trim().to_string();
    let is_detached = branch == "HEAD";
    Ok((branch, is_detached))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn git_error_contains_full_stderr() {
        // 未安装 Git 时跳过
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("gitlensy-git-error-{}", unique));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let message = run_git(&dir, &["status"])
            .expect_err("git status should fail outside a repository")
            .to_string();

        let _ = std::fs::remove_dir_all(&dir);

        // 命令、换行与 Git 的完整 stderr 都应保留，而不是只剩最后一句
        assert!(message.contains("git status failed"));
        assert!(message.contains("not a git repository"));
        assert!(message.contains('\n'));
    }
}
