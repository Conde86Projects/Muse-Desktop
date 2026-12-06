//! Isolamento por `git worktree` via CLI `git` (nao existe metodo MSP para isso).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn git(workspace: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run(mut cmd: Command, what: &str) -> Result<(), String> {
    let out = cmd
        .output()
        .map_err(|e| format!("falha ao executar {what}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{what} falhou: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

fn base_dir(workspace: &Path) -> PathBuf {
    workspace.join(".muse").join("worktrees")
}

pub fn validate_ref_name(value: &str, label: &str) -> Result<(), String> {
    let v = value.trim();
    if v.is_empty() {
        return Err(format!("{label} nao pode ser vazio"));
    }
    if v.starts_with('-') {
        return Err(format!("{label} nao pode comecar com '-'"));
    }
    if v.chars().any(char::is_whitespace) || v.contains("..") {
        return Err(format!(
            "{label} contem caracteres invalidos (espaco ou '..')"
        ));
    }
    Ok(())
}

pub fn validate_worktree_path(workspace: &Path, name: &str) -> Result<PathBuf, String> {
    validate_ref_name(name, "nome do worktree")?;
    if name.contains('/') || name.contains('\\') {
        return Err("nome do worktree nao pode conter separadores de pasta".to_string());
    }
    let base = base_dir(workspace);
    let target = base.join(name);
    if !target.starts_with(&base) {
        return Err("caminho do worktree fora de .muse/worktrees/".to_string());
    }
    Ok(target)
}

/// Cria `<workspace>/.muse/worktrees/<name>` em um branch novo.
pub fn create(
    workspace: &Path,
    name: &str,
    branch: &str,
    base_ref: &str,
) -> Result<PathBuf, String> {
    validate_ref_name(branch, "branch")?;
    validate_ref_name(base_ref, "baseRef")?;
    let target = validate_worktree_path(workspace, name)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("falha ao criar diretorio .muse/worktrees: {e}"))?;
    }
    let mut cmd = git(workspace);
    cmd.args(["worktree", "add", "-b", branch])
        .arg(&target)
        .arg(base_ref);
    run(cmd, "git worktree add")?;
    // Best effort: sem isso o `.muse/` aparece no git status e entra num `git add -A`.
    let _ = ignore_muse_dir(workspace);
    Ok(target)
}

/// Acrescenta `.muse/` em `.git/info/exclude` (local, nao altera o .gitignore do projeto).
fn ignore_muse_dir(workspace: &Path) -> Result<(), String> {
    let out = git(workspace)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output()
        .map_err(|e| e.to_string())?;
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let path = workspace.join(rel);
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if current.lines().any(|l| l.trim() == ".muse/") {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let sep = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    std::fs::write(&path, format!("{current}{sep}.muse/\n")).map_err(|e| e.to_string())
}

/// Remove um worktree sob `.muse/worktrees/` e apaga o branch se ja estiver integrado.
/// O proprio `git worktree remove` (sem `--force`) recusa pasta suja ou com arquivos novos.
pub fn remove(workspace: &Path, path: &Path, branch: &str) -> Result<(), String> {
    validate_ref_name(branch, "branch")?;
    let base = base_dir(workspace);
    let canon_base = base.canonicalize().unwrap_or(base);
    let canon_target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !canon_target.starts_with(&canon_base) {
        return Err("recusado remover worktree fora de .muse/worktrees/".to_string());
    }
    let mut cmd = git(workspace);
    cmd.args(["worktree", "remove"]).arg(&canon_target);
    run(cmd, "git worktree remove")?;
    // `-d` recusa branch com commits nao integrados: nesse caso ele fica.
    let mut cmd = git(workspace);
    cmd.args(["branch", "-d", branch]);
    let _ = run(cmd, "git branch -d");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("muse-wt-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        ] {
            let mut cmd = git(&dir);
            cmd.args(args);
            run(cmd, "git").unwrap();
        }
        dir
    }

    #[test]
    fn validation_blocks_unsafe_names() {
        let ws = PathBuf::from("/tmp/repo");
        assert!(validate_worktree_path(&ws, "feat-1").is_ok());
        assert!(validate_worktree_path(&ws, "-bad").is_err());
        assert!(validate_worktree_path(&ws, "../escape").is_err());
        assert!(validate_worktree_path(&ws, "has space").is_err());
        assert!(validate_ref_name("--exec", "branch").is_err());
    }

    #[test]
    fn remove_refuses_dirty_worktree_and_removes_clean_one() {
        let ws = temp_repo();
        let wt = create(&ws, "wt-a", "muse/wt-a", "HEAD").unwrap();
        std::fs::write(wt.join("novo.txt"), "x").unwrap();
        assert!(remove(&ws, &wt, "muse/wt-a").is_err());
        assert!(wt.exists());
        std::fs::remove_file(wt.join("novo.txt")).unwrap();
        remove(&ws, &wt, "muse/wt-a").unwrap();
        assert!(!wt.exists());
        // o branch tambem foi apagado
        let mut cmd = git(&ws);
        cmd.args(["rev-parse", "--verify", "-q", "muse/wt-a"]);
        assert!(run(cmd, "git").is_err());
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn create_keeps_muse_dir_out_of_git_status() {
        let ws = temp_repo();
        create(&ws, "wt-b", "muse/wt-b", "HEAD").unwrap();
        create(&ws, "wt-c", "muse/wt-c", "HEAD").unwrap(); // 2a vez nao duplica a linha
        let exclude = std::fs::read_to_string(ws.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.lines().filter(|l| *l == ".muse/").count(), 1);
        let out = git(&ws).args(["status", "--porcelain"]).output().unwrap();
        assert!(
            out.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn remove_refuses_path_outside_worktrees() {
        let ws = temp_repo();
        assert!(remove(&ws, &ws, "x").is_err());
        let _ = std::fs::remove_dir_all(&ws);
    }
}
