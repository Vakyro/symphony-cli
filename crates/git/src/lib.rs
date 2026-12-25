//! Wrapper del CLI oficial de Git (STACK §12.1): se ejecuta el `git` del
//! usuario y se parsean solo formatos pensados para máquinas
//! (`--porcelain=v2 -z`, `--numstat -z`, `worktree list --porcelain -z`).
//!
//! Cada llamada corre con `GIT_TERMINAL_PROMPT=0` (nunca pide credenciales)
//! y `LC_ALL=C` (mensajes estables), sin pager ni colores.
//!
//! Con `GIT_OPTIONAL_LOCKS=0` un `status` o `diff` nunca reescribe el índice, y el único
//! escritor (`commit_all`) corre en exclusiva por worktree: en Windows el lector que
//! coincidía con él fallaba con «Permission denied» y en Linux chocaba con `index.lock`.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("no se pudo ejecutar git: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("`git {args}` falló ({code}): {stderr}")]
    Failed {
        args: String,
        code: String,
        stderr: String,
    },
    #[error("salida inesperada de `git {args}`: {detail}")]
    Parse { args: String, detail: String },
    #[error("no se pudieron soltar los enlaces del worktree: {0}")]
    Unlink(#[source] std::io::Error),
    #[error("la rama `{0}` no está integrada en HEAD y no se borró")]
    BranchNotMerged(String),
}

/// Un repositorio (o worktree) sobre el que se corren comandos.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
}

/// Entrada de `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head: Option<String>,
    /// `refs/heads/...` sin el prefijo; `None` si está en detached HEAD.
    pub branch: Option<String>,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub current: bool,
    pub ahead: u32,
    pub behind: u32,
    pub merged: bool,
}

/// Estado de un archivo según `git status --porcelain=v2 -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileStatus {
    /// `1`/`2`: cambio en index (X) y/o worktree (Y), p. ej. `.M`, `A.`, `R.`.
    Changed {
        xy: String,
        path: String,
        renamed_from: Option<String>,
    },
    /// `u`: conflicto de merge.
    Unmerged {
        xy: String,
        path: String,
    },
    Untracked {
        path: String,
    },
    Ignored {
        path: String,
    },
}

impl FileStatus {
    pub fn path(&self) -> &str {
        match self {
            Self::Changed { path, .. }
            | Self::Unmerged { path, .. }
            | Self::Untracked { path }
            | Self::Ignored { path } => path,
        }
    }
}

/// Una línea de `git diff --numstat -z`. `None` en archivos binarios.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumStat {
    pub path: String,
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    pub renamed_from: Option<String>,
}

/// Resultado de `merge-tree --write-tree`: si la rama entra limpia en la base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergePreflight {
    Clean { tree: String },
    Conflicts { paths: Vec<String> },
}

/// Resultado de integrar una rama con `merge --no-ff` (P08.S7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Se creó el commit de merge.
    Merged { commit: String },
    /// Había conflictos: el merge se abortó y el worktree quedó como estaba.
    Conflicts { paths: Vec<String> },
    /// La rama ya estaba incluida: no hay nada que integrar.
    UpToDate,
}

/// Nombre de rama de un agente (IDEA §5.9): `symphony/<sesión>/agent-003`.
/// Rama fija del chat general: una por proyecto, basada en la rama principal (ADR-0006).
pub const CHAT_BRANCH: &str = "symphony/chat";

pub fn agent_branch(session: &str, agent_number: u32) -> String {
    format!("symphony/{session}/agent-{agent_number:03}")
}

/// Versión del git instalado, p. ej. `2.47.1.windows.1`.
pub fn version() -> Result<String, GitError> {
    let out = git_cmd(None, ["--version"])?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim()
        .strip_prefix("git version ")
        .map(str::to_string)
        .ok_or_else(|| GitError::Parse {
            args: "--version".into(),
            detail: text.into_owned(),
        })
}

fn git_cmd<I, S>(cwd: Option<&Path>, args: I) -> Result<Output, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args
        .into_iter()
        .map(|a| a.as_ref().to_os_string())
        .collect();
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.arg("-C").arg(dir);
    }
    cmd.args(["-c", "color.ui=false", "-c", "core.quotepath=false"])
        .args(&args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    let out = cmd.output().map_err(GitError::Spawn)?;
    if out.status.success() {
        return Ok(out);
    }
    Err(GitError::Failed {
        args: args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" "),
        code: out.status.code().map_or("señal".into(), |c| c.to_string()),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

/// Separa una salida `-z` en registros (el último NUL es terminador, no separador).
fn nul_fields(bytes: &[u8]) -> Vec<String> {
    let mut v: Vec<String> = bytes
        .split(|b| *b == 0)
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    if v.last().is_some_and(String::is_empty) {
        v.pop();
    }
    v
}

impl Repo {
    /// Abre el repositorio que contiene `path` (su raíz de trabajo).
    pub fn discover(path: &Path) -> Result<Self, GitError> {
        let out = git_cmd(Some(path), ["rev-parse", "--show-toplevel"])?;
        let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(Self {
            root: PathBuf::from(top),
        })
    }

    /// ¿Este repo ignora la carpeta `path`? Un worktree suyo nacería sin ella.
    pub fn ignores(&self, path: &Path) -> bool {
        git_cmd(
            Some(&self.root),
            [OsStr::new("check-ignore"), path.as_os_str()],
        )
        .is_ok()
    }

    /// Crea un repositorio en `path` (y la carpeta si falta) con un commit inicial vacío: sin él
    /// no se pueden crear worktrees. Si git no tiene identidad configurada usa una de Symphony
    /// solo para ese commit.
    pub fn init(path: &Path, branch: &str) -> Result<Self, GitError> {
        std::fs::create_dir_all(path).map_err(GitError::Unlink)?;
        git_cmd(Some(path), ["init", "-q", "-b", branch])?;
        let configured = |key: &str| {
            git_cmd(Some(path), ["config", key])
                .is_ok_and(|o| !o.stdout.iter().all(u8::is_ascii_whitespace))
        };
        let mut args: Vec<&str> = Vec::new();
        if !configured("user.name") || !configured("user.email") {
            args.extend([
                "-c",
                "user.name=Symphony",
                "-c",
                "user.email=symphony@localhost",
            ]);
        }
        args.extend(["commit", "-q", "--allow-empty", "-m", "Inicio del proyecto"]);
        git_cmd(Some(path), args)?;
        Self::discover(path)
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Candado de lectura/escritura del índice de este worktree (compartido en todo el proceso).
    fn index_lock(&self) -> Arc<RwLock<()>> {
        static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<RwLock<()>>>>> =
            LazyLock::new(Mutex::default);
        let mut locks = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(locks.entry(self.root.clone()).or_default())
    }

    fn run<I, S>(&self, args: I) -> Result<Output, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let lock = self.index_lock();
        let _shared = lock.read().unwrap_or_else(PoisonError::into_inner);
        git_cmd(Some(&self.root), args)
    }

    fn text<I, S>(&self, args: I) -> Result<String, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Ok(String::from_utf8_lossy(&self.run(args)?.stdout)
            .trim()
            .to_string())
    }

    pub fn head_commit(&self) -> Result<String, GitError> {
        self.text(["rev-parse", "HEAD"])
    }

    /// Cuántos commits tiene `head` que `base` no tiene (`base..head`).
    pub fn commits_ahead(&self, base: &str, head: &str) -> Result<u32, GitError> {
        let range = format!("{base}..{head}");
        Ok(self
            .text(["rev-list", "--count", &range])?
            .trim()
            .parse()
            .unwrap_or(0))
    }

    /// Hora (segundos desde epoch) del último commit de `rev`.
    pub fn commit_time(&self, rev: &str) -> Result<i64, GitError> {
        Ok(self
            .text(["log", "-1", "--format=%ct", rev])?
            .trim()
            .parse()
            .unwrap_or(0))
    }

    /// Archivos que `head` cambió desde su ancestro común con `base` (`base...head`).
    pub fn changed_paths(&self, base: &str, head: &str) -> Result<Vec<String>, GitError> {
        let range = format!("{base}...{head}");
        let out = self.run(["diff", "--name-only", "-z", range.as_str()])?;
        Ok(nul_fields(&out.stdout))
    }

    /// El diff de lo que `head` cambió desde su ancestro común con `base`.
    pub fn diff_range(&self, base: &str, head: &str) -> Result<String, GitError> {
        let range = format!("{base}...{head}");
        let out = self.run(["diff", range.as_str()])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// ¿Existe la rama local `name`?
    pub fn branch_exists(&self, name: &str) -> Result<bool, GitError> {
        let refname = format!("refs/heads/{name}");
        let r = git_cmd(
            Some(&self.root),
            ["show-ref", "--verify", "--quiet", refname.as_str()],
        );
        match r {
            Ok(_) => Ok(true),
            Err(GitError::Failed { code, .. }) if code == "1" => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// ¿El worktree no tiene cambios en archivos versionados ni conflictos pendientes?
    /// (Los archivos sin seguimiento no cuentan: no estorban a un merge.)
    pub fn is_clean(&self) -> Result<bool, GitError> {
        Ok(self
            .text(["status", "--porcelain", "--untracked-files=no"])?
            .is_empty())
    }

    /// Sin ningún cambio, tampoco archivos nuevos sin seguimiento (los ignorados no cuentan):
    /// lo que hay que comprobar antes de borrar un worktree.
    pub fn has_no_work(&self) -> Result<bool, GitError> {
        Ok(self.text(["status", "--porcelain"])?.is_empty())
    }

    /// Estado completo del worktree en un formato estable, incluidos los archivos sin seguimiento.
    pub fn status_porcelain(&self) -> Result<String, GitError> {
        self.text(["status", "--porcelain"])
    }

    /// Integra `branch` en la rama actual con un commit de merge (`--no-ff`). Con conflictos
    /// aborta el merge y devuelve los archivos, sin dejar el worktree a medias.
    pub fn merge_no_ff(&self, branch: &str, message: &str) -> Result<MergeOutcome, GitError> {
        let lock = self.index_lock();
        let _exclusive = lock.write().unwrap_or_else(PoisonError::into_inner);
        let run = |args: &[&str]| git_cmd(Some(&self.root), args);
        let before = run(&["rev-parse", "HEAD"])?;
        match run(&["merge", "--no-ff", "-m", message, branch]) {
            Ok(_) => {
                let after = run(&["rev-parse", "HEAD"])?;
                if after.stdout == before.stdout {
                    return Ok(MergeOutcome::UpToDate);
                }
                Ok(MergeOutcome::Merged {
                    commit: String::from_utf8_lossy(&after.stdout).trim().to_string(),
                })
            }
            Err(GitError::Failed { .. }) => {
                let unmerged = run(&["diff", "--name-only", "--diff-filter=U", "-z"])
                    .map(|o| nul_fields(&o.stdout))
                    .unwrap_or_default();
                let _ = run(&["merge", "--abort"]);
                if unmerged.is_empty() {
                    return Err(GitError::Failed {
                        args: format!("merge --no-ff {branch}"),
                        code: "1".into(),
                        stderr: "el merge falló sin conflictos de archivos".into(),
                    });
                }
                Ok(MergeOutcome::Conflicts { paths: unmerged })
            }
            Err(e) => Err(e),
        }
    }

    /// Añade `pattern` a `info/exclude` del repositorio (local, nunca versionado) si falta:
    /// un archivo temporal de Symphony no entra en `git add -A` ni en el diff del agente.
    pub fn exclude_locally(&self, pattern: &str) -> Result<(), GitError> {
        let raw = self.text(["rev-parse", "--git-path", "info/exclude"])?;
        let path = Path::new(&raw);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current.lines().any(|l| l.trim() == pattern) {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(GitError::Unlink)?;
        }
        let mut next = current;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(pattern);
        next.push('\n');
        std::fs::write(&path, next).map_err(GitError::Unlink)
    }

    /// `git add -A` y commit con `message`. `None` si no había nada que guardar.
    pub fn commit_all(&self, message: &str) -> Result<Option<String>, GitError> {
        let lock = self.index_lock();
        let _exclusive = lock.write().unwrap_or_else(PoisonError::into_inner);
        let git = |args: &[&str]| git_cmd(Some(&self.root), args);
        git(&["add", "-A"])?;
        if git(&["status", "--porcelain"])?.stdout.is_empty() {
            return Ok(None);
        }
        git(&["commit", "-q", "-m", message])?;
        let head = git(&["rev-parse", "HEAD"])?;
        Ok(Some(
            String::from_utf8_lossy(&head.stdout).trim().to_string(),
        ))
    }

    /// Rama actual, o `None` en detached HEAD.
    pub fn current_branch(&self) -> Result<Option<String>, GitError> {
        let b = self.text(["branch", "--show-current"])?;
        Ok((!b.is_empty()).then_some(b))
    }

    /// Ramas locales con divergencia respecto al upstream y si ya están integradas en HEAD.
    pub fn branches(&self) -> Result<Vec<BranchInfo>, GitError> {
        let current = self.current_branch()?;
        let refs = self.text([
            "for-each-ref",
            "--format=%(refname:short)%09%(upstream:short)%09x",
            "refs/heads",
        ])?;
        refs.lines()
            .map(|line| {
                let mut fields = line.splitn(3, '\t');
                let (Some(name), Some(upstream), Some(_)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    return Err(GitError::Parse {
                        args: "for-each-ref".into(),
                        detail: line.into(),
                    });
                };
                let (ahead, behind) = if upstream.is_empty() {
                    (0, 0)
                } else {
                    let counts = self.text([
                        "rev-list",
                        "--left-right",
                        "--count",
                        &format!("{upstream}...{name}"),
                    ])?;
                    let mut counts = counts.split_whitespace();
                    let behind = counts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                    let ahead = counts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                    (ahead, behind)
                };
                let merged = match git_cmd(
                    Some(&self.root),
                    ["merge-base", "--is-ancestor", name, "HEAD"],
                ) {
                    Ok(_) => true,
                    Err(GitError::Failed { code, .. }) if code == "1" => false,
                    Err(error) => return Err(error),
                };
                Ok(BranchInfo {
                    name: name.into(),
                    current: current.as_deref() == Some(name),
                    ahead,
                    behind,
                    merged,
                })
            })
            .collect()
    }

    pub fn checkout(&self, branch: &str) -> Result<(), GitError> {
        self.run(["check-ref-format", "--branch", branch])?;
        self.run(["checkout", branch])?;
        Ok(())
    }

    /// `git worktree add -b <branch> <path> <base>`: worktree nuevo con rama nueva.
    pub fn worktree_add(
        &self,
        path: &Path,
        branch: &str,
        base_ref: &str,
    ) -> Result<Repo, GitError> {
        self.run([
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-b"),
            OsStr::new(branch),
            path.as_os_str(),
            OsStr::new(base_ref),
        ])?;
        Ok(Repo::at(path))
    }

    pub fn worktree_list(&self) -> Result<Vec<WorktreeInfo>, GitError> {
        let out = self.run(["worktree", "list", "--porcelain", "-z"])?;
        let mut list = Vec::new();
        let mut cur: Option<WorktreeInfo> = None;
        for field in nul_fields(&out.stdout) {
            if field.is_empty() {
                list.extend(cur.take());
                continue;
            }
            let (key, value) = field.split_once(' ').unwrap_or((field.as_str(), ""));
            if key == "worktree" {
                list.extend(cur.take());
                cur = Some(WorktreeInfo {
                    path: PathBuf::from(value),
                    head: None,
                    branch: None,
                    bare: false,
                    locked: false,
                    prunable: false,
                });
                continue;
            }
            let Some(wt) = cur.as_mut() else {
                return Err(GitError::Parse {
                    args: "worktree list".into(),
                    detail: format!("campo sin worktree: {field}"),
                });
            };
            match key {
                "HEAD" => wt.head = Some(value.to_string()),
                "branch" => {
                    wt.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_string(),
                    )
                }
                "bare" => wt.bare = true,
                "locked" => wt.locked = true,
                "prunable" => wt.prunable = true,
                _ => {}
            }
        }
        list.extend(cur);
        Ok(list)
    }

    /// Quita el worktree. Con `force`, aunque tenga cambios sin commitear.
    ///
    /// Antes suelta los enlaces del primer nivel (p. ej. `node_modules` → repo base,
    /// estrategia `LINK`): en Windows `git worktree remove --force` sigue las junctions
    /// y borraría lo que hay del otro lado.
    pub fn worktree_remove(&self, path: &Path, force: bool) -> Result<(), GitError> {
        unlink_top_level_links(path).map_err(GitError::Unlink)?;
        let mut args = vec![OsStr::new("worktree"), OsStr::new("remove")];
        if force {
            args.push(OsStr::new("--force"));
        }
        args.push(path.as_os_str());
        self.run(args)?;
        Ok(())
    }

    /// Limpia registros de worktrees cuyo directorio ya no existe.
    pub fn worktree_prune(&self) -> Result<(), GitError> {
        self.run(["worktree", "prune"])?;
        Ok(())
    }

    pub fn delete_branch(&self, branch: &str, force: bool) -> Result<(), GitError> {
        if !force {
            match git_cmd(
                Some(&self.root),
                ["merge-base", "--is-ancestor", branch, "HEAD"],
            ) {
                Ok(_) => {}
                Err(GitError::Failed { code, .. }) if code == "1" => {
                    return Err(GitError::BranchNotMerged(branch.into()));
                }
                Err(error) => return Err(error),
            }
        }
        self.run(["branch", if force { "-D" } else { "-d" }, "--", branch])?;
        Ok(())
    }

    pub fn status(&self) -> Result<Vec<FileStatus>, GitError> {
        let out = self.run(["status", "--porcelain=v2", "-z", "--untracked-files=all"])?;
        let fields = nul_fields(&out.stdout);
        let mut entries = Vec::new();
        let mut i = 0;
        let bad = |f: &str| GitError::Parse {
            args: "status --porcelain=v2".into(),
            detail: f.to_string(),
        };
        while i < fields.len() {
            let f = &fields[i];
            let kind = f.chars().next().unwrap_or(' ');
            match kind {
                // 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
                '1' => {
                    let parts: Vec<&str> = f.splitn(9, ' ').collect();
                    let (Some(xy), Some(path)) = (parts.get(1), parts.get(8)) else {
                        return Err(bad(f));
                    };
                    entries.push(FileStatus::Changed {
                        xy: xy.to_string(),
                        path: path.to_string(),
                        renamed_from: None,
                    });
                }
                // 2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path> NUL <origPath>
                '2' => {
                    let parts: Vec<&str> = f.splitn(10, ' ').collect();
                    let (Some(xy), Some(path)) = (parts.get(1), parts.get(9)) else {
                        return Err(bad(f));
                    };
                    i += 1;
                    let from = fields.get(i).cloned().ok_or_else(|| bad(f))?;
                    entries.push(FileStatus::Changed {
                        xy: xy.to_string(),
                        path: path.to_string(),
                        renamed_from: Some(from),
                    });
                }
                // u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
                'u' => {
                    let parts: Vec<&str> = f.splitn(11, ' ').collect();
                    let (Some(xy), Some(path)) = (parts.get(1), parts.get(10)) else {
                        return Err(bad(f));
                    };
                    entries.push(FileStatus::Unmerged {
                        xy: xy.to_string(),
                        path: path.to_string(),
                    });
                }
                '?' => entries.push(FileStatus::Untracked {
                    path: f[2..].to_string(),
                }),
                '!' => entries.push(FileStatus::Ignored {
                    path: f[2..].to_string(),
                }),
                '#' => {}
                _ => return Err(bad(f)),
            }
            i += 1;
        }
        Ok(entries)
    }

    /// Diff del worktree contra `base` (incluye cambios sin commitear), sin diff externo.
    pub fn diff(&self, base: &str) -> Result<String, GitError> {
        let out = self.run(["diff", "--no-ext-diff", "--no-color", base])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn diff_numstat(&self, base: &str) -> Result<Vec<NumStat>, GitError> {
        let out = self.run(["diff", "--no-ext-diff", "--numstat", "-z", "-M", base])?;
        let fields = nul_fields(&out.stdout);
        let mut stats = Vec::new();
        let mut i = 0;
        while i < fields.len() {
            // "<add>\t<del>\t<path>" o, en renames, "<add>\t<del>\t" NUL <from> NUL <to>
            let mut parts = fields[i].splitn(3, '\t');
            let (Some(a), Some(d), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
                return Err(GitError::Parse {
                    args: "diff --numstat".into(),
                    detail: fields[i].clone(),
                });
            };
            let (path, renamed_from) = if rest.is_empty() {
                let from = fields.get(i + 1).cloned();
                let to = fields.get(i + 2).cloned();
                i += 2;
                match (from, to) {
                    (Some(from), Some(to)) => (to, Some(from)),
                    _ => {
                        return Err(GitError::Parse {
                            args: "diff --numstat".into(),
                            detail: "rename incompleto".into(),
                        });
                    }
                }
            } else {
                (rest.to_string(), None)
            };
            stats.push(NumStat {
                path,
                added: a.parse().ok(),
                deleted: d.parse().ok(),
                renamed_from,
            });
            i += 1;
        }
        Ok(stats)
    }

    /// ¿La rama `theirs` entra limpia en `ours`? Sin tocar ningún worktree.
    pub fn merge_preflight(&self, ours: &str, theirs: &str) -> Result<MergePreflight, GitError> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args([
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                "-z",
                ours,
                theirs,
            ])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(GitError::Spawn)?;
        let fields = nul_fields(&out.stdout);
        let tree = fields.first().cloned().unwrap_or_default();
        // Exit 1 significa "conflictos" y también "no se pudo mergear" (p. ej. rama inexistente).
        // Solo el primero trae el OID del tree resultante.
        let has_tree = matches!(tree.len(), 40 | 64) && tree.bytes().all(|b| b.is_ascii_hexdigit());
        match out.status.code() {
            Some(0) => Ok(MergePreflight::Clean { tree }),
            // 1 = hay conflictos: después del tree vienen los archivos en conflicto.
            Some(1) if has_tree => {
                let mut paths: Vec<String> = fields
                    .into_iter()
                    .skip(1)
                    .filter(|p| !p.is_empty())
                    .collect();
                paths.dedup();
                Ok(MergePreflight::Conflicts { paths })
            }
            code => Err(GitError::Failed {
                args: format!("merge-tree --write-tree {ours} {theirs}"),
                code: code.map_or("señal".into(), |c| c.to_string()),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            }),
        }
    }
}

/// Quita (sin seguirlos) los symlinks y junctions del primer nivel de `dir`.
fn unlink_top_level_links(dir: &Path) -> std::io::Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let meta = std::fs::symlink_metadata(entry.path())?;
        if !is_link(&meta) {
            continue;
        }
        // Un enlace a directorio se quita con remove_dir en Windows; en Unix es un archivo.
        let removed =
            std::fs::remove_file(entry.path()).or_else(|_| std::fs::remove_dir(entry.path()));
        removed?;
    }
    Ok(())
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub mod deps;
