//! `accord plan`, `accord selector`, `accord project`, `accord skill` and
//! `accord ui`: the configuration repository (docs/PLANS.md "Authoring
//! plans") through the daemon's MCP tools, the shipped plan-authoring skill,
//! and the web editor's sign-in URL.

use std::io::{Read, Write};
use std::path::PathBuf;

use clap::Subcommand;
use serde_json::{Value, json};

use super::{App, CliError, Result, opt, plain, render_table, user_home, write_private};

/// The plan-authoring skill shipped in this binary.
pub const SKILL: &str = accord_mcp::tools::PLAN_AUTHOR_SKILL;
/// The skill's directory name.
pub const SKILL_NAME: &str = "accord-plan-author";

/// `accord plan …`
#[derive(Debug, Subcommand)]
pub enum PlanCmd {
    /// Write the built-in plans and a commented selector.yaml into the
    /// configuration repository for editing (existing files are kept).
    Init {
        /// Overwrite existing files.
        #[arg(long)]
        force: bool,
    },
    /// List plans: built-in, user and overrides, valid or not.
    List,
    /// Print a plan's YAML (--json: YAML, parsed form and problems).
    Show {
        /// Plan name.
        name: String,
        /// Print the whole document as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validate a plan file without saving it (exit 1 when invalid).
    Validate {
        /// Plan YAML file (- = stdin).
        file: String,
    },
    /// Show the resolved plan at every difficulty: a saved plan by name, or
    /// an unsaved plan file with --file (as if saved under its name).
    Preview {
        /// Plan name (default: the project's plan, else the selector's).
        #[arg(conflicts_with = "file")]
        name: Option<String>,
        /// Preview this unsaved plan YAML file instead (- = stdin).
        #[arg(long)]
        file: Option<String>,
        /// Apply this project's defaults and selector overrides.
        #[arg(long)]
        project: Option<String>,
        /// Phase ids to skip (comma-separated or repeated).
        #[arg(long, value_delimiter = ',')]
        skip: Vec<String>,
        /// Only this difficulty (trivial, small, medium, large).
        #[arg(long)]
        difficulty: Option<String>,
    },
    /// Validate and commit a plan file (its `name` names the plan).
    Save {
        /// Plan YAML file (- = stdin).
        file: String,
        /// Why; placed in the commit message.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
    /// Delete a user plan (a built-in of the same name comes back).
    Delete {
        /// Plan name.
        name: String,
        /// Why; placed in the commit message.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
    /// List commits of the configuration repository.
    History {
        /// Only commits touching this file (e.g. plans/docs.yaml).
        #[arg(long)]
        file: Option<String>,
        /// Most commits to show.
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Print one commit's diff.
    Diff {
        /// Commit id (hex).
        commit: String,
        /// Only this file.
        #[arg(long)]
        file: Option<String>,
    },
    /// Restore a file (or everything) to its content at a commit, as a new
    /// commit.
    Rollback {
        /// Commit id (hex).
        commit: String,
        /// Only this file (e.g. plans/docs.yaml).
        #[arg(long)]
        file: Option<String>,
        /// Why; placed in the commit message.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
}

/// `accord selector …`
#[derive(Debug, Subcommand)]
pub enum SelectorCmd {
    /// Print selector.yaml (or the default; --json: with problems).
    Show {
        /// Print the whole document as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validate and commit selector.yaml from a file.
    Save {
        /// YAML file (- = stdin).
        file: String,
        /// Why; placed in the commit message.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
}

/// `accord project …`
#[derive(Debug, Subcommand)]
pub enum ProjectCmd {
    /// List the per-project defaults of projects.yaml.
    List,
    /// Show one project, by name or by repository path.
    Show {
        /// Project name, or a path (contains '/' or is '.').
        project: String,
    },
    /// Add or update a project (fields not given are kept).
    Set {
        /// Project name.
        name: String,
        /// Repository path (required for a new project).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Default plan ("" = let the selector decide).
        #[arg(long)]
        plan: Option<String>,
        /// Notes for apps and the selector agent ("" = none).
        #[arg(long)]
        notes: Option<String>,
        /// YAML or JSON file with selector fields overriding selector.yaml
        /// for this project.
        #[arg(long, value_name = "FILE")]
        selector: Option<String>,
        /// Why; placed in the commit message.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
    /// Remove a project from projects.yaml.
    Delete {
        /// Project name.
        name: String,
        /// Why; placed in the commit message.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
}

/// `accord skill …` (the shipped plan-authoring skill; no service needed)
#[derive(Debug, Subcommand)]
pub enum SkillCmd {
    /// Install the accord-plan-author skill for Claude Code / Claude
    /// Desktop: writes <dir>/accord-plan-author/SKILL.md.
    Install {
        /// Claude skills directory (default: ~/.claude/skills).
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Replace an existing, different SKILL.md.
        #[arg(long)]
        force: bool,
    },
    /// Write a zip (accord-plan-author/SKILL.md) to upload in the Claude
    /// app (Settings → Capabilities → Skills).
    Export {
        /// Output file.
        #[arg(long, default_value = "accord-plan-author.zip")]
        out: PathBuf,
    },
    /// Print the skill.
    Show,
}

impl App {
    fn read_file(&mut self, file: &str) -> Result<String> {
        if file == "-" {
            let mut s = String::new();
            self.io.stdin.read_to_string(&mut s)?;
            Ok(s)
        } else {
            std::fs::read_to_string(file).map_err(|e| CliError::Other(format!("{file}: {e}")))
        }
    }

    /// Prints the problems of a validation to stderr.
    fn report_problems(&mut self, problems: &Value) {
        for p in problems.as_array().into_iter().flatten() {
            let path = p["path"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("(root)");
            let at = match (p["line"].as_u64(), p["column"].as_u64()) {
                (Some(l), Some(c)) => format!(" (line {l}, column {c})"),
                (Some(l), None) => format!(" (line {l})"),
                _ => String::new(),
            };
            let _ = writeln!(
                self.io.stderr,
                "  {path}: {}{at}",
                p["message"].as_str().unwrap_or_default()
            );
        }
    }

    pub(crate) async fn plan(&mut self, c: PlanCmd) -> Result<()> {
        match c {
            PlanCmd::Init { force } => {
                self.print_call("accord_init_plans", json!({"force": force, "via": "cli"}))
                    .await
            }
            PlanCmd::List => {
                let v = self.call("accord_list_plans", json!({})).await?;
                let plans = v["plans"].as_array().cloned().unwrap_or_default();
                if self.cli.pretty {
                    let rows: Vec<Vec<String>> = plans
                        .iter()
                        .map(|p| {
                            let phases: Vec<String> = p["phases"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|ph| plain(&ph["id"]))
                                .collect();
                            vec![
                                plain(&p["name"]),
                                plain(&p["source"]),
                                if p["valid"].as_bool() == Some(true) {
                                    "yes".into()
                                } else {
                                    "NO".into()
                                },
                                phases.join(","),
                                plain(&p["use_when"]),
                            ]
                        })
                        .collect();
                    let t = render_table(&["plan", "source", "valid", "phases", "use when"], &rows);
                    self.text(&t)
                } else {
                    self.out(&Value::Array(plans))
                }
            }
            PlanCmd::Show { name, json } => {
                let v = self.call("accord_get_plan", json!({"name": name})).await?;
                if json {
                    self.out(&v)
                } else {
                    let y = v["yaml"].as_str().unwrap_or_default().to_owned();
                    self.text(&y)
                }
            }
            PlanCmd::Validate { file } => {
                let yaml = self.read_file(&file)?;
                let v = self
                    .call("accord_validate_plan", json!({"yaml": yaml}))
                    .await?;
                self.out(&v)?;
                if v["valid"].as_bool() == Some(true) {
                    Ok(())
                } else {
                    let n = v["problems"].as_array().map_or(0, Vec::len);
                    let _ = writeln!(self.io.stderr, "{file}: {n} problem(s):");
                    self.report_problems(&v["problems"]);
                    Err(CliError::Other("the plan is invalid".into()))
                }
            }
            PlanCmd::Preview {
                name,
                file,
                project,
                skip,
                difficulty,
            } => {
                let mut a = json!({});
                if let Some(f) = file {
                    a["yaml"] = json!(self.read_file(&f)?);
                }
                opt(&mut a, "plan", name);
                opt(&mut a, "project", project);
                opt(&mut a, "difficulty", difficulty);
                if !skip.is_empty() {
                    a["skip_phases"] = json!(skip);
                }
                let v = self.call("accord_preview_plan", a).await?;
                if self.cli.pretty {
                    let t = render_preview(&v);
                    self.text(&t)
                } else {
                    self.out(&v)
                }
            }
            PlanCmd::Save { file, message } => {
                let yaml = self.read_file(&file)?;
                let mut a = json!({"yaml": yaml, "via": "cli"});
                opt(&mut a, "message", message);
                match self.call("accord_save_plan", a).await {
                    Ok(mut v) => {
                        if v["changed"] == json!(false)
                            && let Some(o) = v.as_object_mut()
                        {
                            // no commit was made: no subject to report
                            o.remove("subject");
                            let plan = o.get("plan").and_then(Value::as_str).unwrap_or_default();
                            let note =
                                format!("nothing changed: plan {plan} already has this content");
                            o.insert("message".into(), json!(note));
                        }
                        self.out(&v)
                    }
                    Err(CliError::Tool(e)) => {
                        if let Some(p) = e.details.as_ref().and_then(|d| d.get("problems")) {
                            let p = p.clone();
                            let _ = writeln!(self.io.stderr, "{file}: not saved:");
                            self.report_problems(&p);
                        }
                        Err(CliError::Tool(e))
                    }
                    Err(e) => Err(e),
                }
            }
            PlanCmd::Delete { name, message } => {
                let mut a = json!({"name": name, "via": "cli"});
                opt(&mut a, "message", message);
                self.print_call("accord_delete_plan", a).await
            }
            PlanCmd::History { file, limit } => {
                let mut a = json!({"limit": limit.clamp(1, 200)});
                opt(&mut a, "file", file);
                let v = self.call("accord_config_history", a).await?;
                let commits = v["commits"].as_array().cloned().unwrap_or_default();
                if self.cli.pretty {
                    let rows: Vec<Vec<String>> = commits
                        .iter()
                        .map(|c| {
                            let who = match c["actor"].as_str() {
                                Some(a) => a.to_owned(),
                                None if c["outside_edit"].as_bool() == Some(true) => {
                                    "outside".into()
                                }
                                None => "accord".into(),
                            };
                            vec![
                                plain(&c["short_id"]),
                                plain(&c["time"]),
                                who,
                                plain(&c["subject"]),
                            ]
                        })
                        .collect();
                    let t = render_table(&["commit", "time", "by", "subject"], &rows);
                    self.text(&t)
                } else {
                    self.out(&Value::Array(commits))
                }
            }
            PlanCmd::Diff { commit, file } => {
                let mut a = json!({"limit": 1, "diff_commit": commit});
                opt(&mut a, "file", file);
                let v = self.call("accord_config_history", a).await?;
                let d = v["diff"]["diff"].as_str().unwrap_or_default().to_owned();
                self.text(&d)
            }
            PlanCmd::Rollback {
                commit,
                file,
                message,
            } => {
                let mut a = json!({"commit": commit, "via": "cli"});
                opt(&mut a, "file", file);
                opt(&mut a, "message", message);
                self.print_call("accord_config_rollback", a).await
            }
        }
    }

    pub(crate) async fn selector(&mut self, c: SelectorCmd) -> Result<()> {
        match c {
            SelectorCmd::Show { json } => {
                let v = self.call("accord_get_selector", json!({})).await?;
                if json {
                    self.out(&v)
                } else {
                    let y = v["yaml"].as_str().unwrap_or_default().to_owned();
                    self.text(&y)
                }
            }
            SelectorCmd::Save { file, message } => {
                let yaml = self.read_file(&file)?;
                let mut a = json!({"yaml": yaml, "via": "cli"});
                opt(&mut a, "message", message);
                self.print_call("accord_save_selector", a).await
            }
        }
    }

    pub(crate) async fn project(&mut self, c: ProjectCmd) -> Result<()> {
        match c {
            ProjectCmd::List => {
                let v = self.call("accord_list_projects", json!({})).await?;
                if self.cli.pretty {
                    let rows: Vec<Vec<String>> = v["projects"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|p| {
                            vec![
                                plain(&p["name"]),
                                plain(&p["repo"]),
                                plain(&p["plan"]),
                                plain(&p["notes"]),
                            ]
                        })
                        .collect();
                    let t = render_table(&["project", "repo", "plan", "notes"], &rows);
                    self.text(&t)
                } else {
                    self.out(&v)
                }
            }
            ProjectCmd::Show { project } => {
                let a = if project.contains('/') || project == "." {
                    json!({"repo": std::path::absolute(&project)?.display().to_string()})
                } else {
                    json!({"name": project})
                };
                self.print_call("accord_get_project", a).await
            }
            ProjectCmd::Set {
                name,
                repo,
                plan,
                notes,
                selector,
                message,
            } => {
                let mut p = match self.call("accord_get_project", json!({"name": name})).await {
                    Ok(v) => v["project"].clone(),
                    Err(CliError::Tool(e)) if e.code == "not_found" => json!({"name": name}),
                    Err(e) => return Err(e),
                };
                if let Some(r) = repo {
                    p["repo"] = json!(std::path::absolute(r)?.display().to_string());
                }
                if p.get("repo").and_then(Value::as_str).is_none() {
                    return Err(CliError::Usage(format!(
                        "project set: {name} is a new project; give --repo"
                    )));
                }
                set_or_clear(&mut p, "plan", plan);
                set_or_clear(&mut p, "notes", notes);
                if let Some(f) = selector {
                    let text = self.read_file(&f)?;
                    let sel: Value = serde_saphyr::from_str(&text)
                        .map_err(|e| CliError::Usage(format!("{f}: {e}")))?;
                    if !sel.is_object() {
                        return Err(CliError::Usage(format!("{f}: expected a mapping")));
                    }
                    p["selector"] = sel;
                }
                let mut a = json!({"project": p, "via": "cli"});
                opt(&mut a, "message", message);
                self.print_call("accord_save_project", a).await
            }
            ProjectCmd::Delete { name, message } => {
                let mut a = json!({"name": name, "via": "cli"});
                opt(&mut a, "message", message);
                self.print_call("accord_delete_project", a).await
            }
        }
    }

    pub(crate) fn skill(&mut self, c: SkillCmd) -> Result<()> {
        match c {
            SkillCmd::Show => self.text(SKILL),
            SkillCmd::Install { dir, force } => {
                let dir = match dir {
                    Some(d) => d,
                    None => user_home()
                        .ok_or_else(|| {
                            CliError::Other("cannot find the home directory; pass --dir".into())
                        })?
                        .join(".claude")
                        .join("skills"),
                };
                let target_dir = dir.join(SKILL_NAME);
                let target = target_dir.join("SKILL.md");
                match std::fs::read(&target) {
                    Ok(existing) if existing == SKILL.as_bytes() => {
                        return self.out(&json!({
                            "installed": target.display().to_string(),
                            "changed": false,
                        }));
                    }
                    Ok(_) if !force => {
                        return Err(CliError::Other(format!(
                            "{} exists and differs from this version's skill; pass --force to replace it",
                            target.display()
                        )));
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(CliError::Other(format!("{}: {e}", target.display()))),
                }
                std::fs::create_dir_all(&target_dir)
                    .map_err(|e| CliError::Other(format!("{}: {e}", target_dir.display())))?;
                std::fs::write(&target, SKILL)
                    .map_err(|e| CliError::Other(format!("{}: {e}", target.display())))?;
                self.out(&json!({"installed": target.display().to_string(), "changed": true}))
            }
            SkillCmd::Export { out } => {
                let name = format!("{SKILL_NAME}/SKILL.md");
                let zip = stored_zip(&[(name.as_str(), SKILL.as_bytes())]);
                write_private(&out, &zip)?;
                self.out(&json!({
                    "written": out.display().to_string(),
                    "contains": [name],
                    "bytes": zip.len(),
                }))
            }
        }
    }

    pub(crate) async fn ui(&mut self, open: bool, command: Option<super::UiCmd>) -> Result<()> {
        #[cfg(target_os = "macos")]
        super::autostart::ensure(&self.cli, &self.data_dir()).await?;
        let accord_mcp::Upstream {
            url,
            token,
            instance_key: key,
        } = self.endpoint()?;
        let token = token.ok_or_else(|| CliError::Other("no user token".into()))?;
        if let Some(super::UiCmd::Set(super::UiSetting::Port { port })) = command {
            let actual =
                accord_mcp::set_editor_port(&url, &token, key.as_deref(), port.get()).await?;
            self.out(&json!({"preferred_port":port,"port":actual}))?;
            if !open {
                return Ok(());
            }
        }
        let link = accord_mcp::editor_session_url(&url, &token, key.as_deref()).await?;
        self.text(&format!("{link}\n"))?;
        if open {
            let opener = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            let status = std::process::Command::new(opener)
                .arg(&link)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map_err(|e| CliError::Other(format!("{opener}: {e}")))?;
            if !status.success() {
                return Err(CliError::Other(format!("{opener} failed ({status})")));
            }
        }
        Ok(())
    }
}

fn set_or_clear(p: &mut Value, k: &str, v: Option<String>) {
    let Some(v) = v else { return };
    let Some(obj) = p.as_object_mut() else { return };
    if v.trim().is_empty() {
        obj.remove(k);
    } else {
        obj.insert(k.to_owned(), Value::String(v));
    }
}

/// A table: one row per phase, one column per difficulty, cells
/// `author / checker` profiles.
fn render_preview(v: &Value) -> String {
    let entries = v["entries"].as_array().cloned().unwrap_or_default();
    let prof = |a: &Value| -> String {
        let p = &a["profile"];
        if let Some(s) = p.get("fixed").and_then(Value::as_str) {
            s.to_owned()
        } else if let Some(l) = p.get("one_of").and_then(Value::as_array) {
            let names: Vec<String> = l.iter().map(plain).collect();
            format!("one of {}", names.join("|"))
        } else {
            plain(p)
        }
    };
    let mut header = vec!["phase".to_owned()];
    let mut ids: Vec<String> = Vec::new();
    for e in &entries {
        header.push(plain(&e["difficulty"]));
        for ph in e["resolved"]["phases"].as_array().into_iter().flatten() {
            let id = plain(&ph["id"]);
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let rows: Vec<Vec<String>> = ids
        .iter()
        .map(|id| {
            let mut row = vec![id.clone()];
            for e in &entries {
                let ph = e["resolved"]["phases"]
                    .as_array()
                    .and_then(|a| a.iter().find(|p| p["id"].as_str() == Some(id)));
                row.push(match ph {
                    None => "-".into(),
                    Some(ph) => {
                        let mut cell = prof(&ph["author"]);
                        if ph["check"].is_object() {
                            cell.push_str(&format!(" / {}", prof(&ph["check"]["agent"])));
                        }
                        if ph["human_approve"].as_bool() == Some(true) {
                            cell.push_str(" +you");
                        }
                        cell
                    }
                });
            }
            row
        })
        .collect();
    let h: Vec<&str> = header.iter().map(String::as_str).collect();
    let mut out = format!("plan {}\n", plain(&v["plan"]));
    out.push_str(&render_table(&h, &rows));
    out
}

// ------------------------------------------------------------------- zip

/// CRC-32 (IEEE 802.3), as zip uses.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// A zip archive of `files` (name, content), stored without compression,
/// dated 1980-01-01 so the output is reproducible.
pub fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    const DOS_TIME: u16 = 0;
    const DOS_DATE: u16 = (1 << 5) | 1; // 1980-01-01
    fn u16le(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn u32le(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    let len32 = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let len16 = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = len32(out.len());
        let crc = crc32(data);
        // Local file header.
        u32le(&mut out, 0x0403_4b50);
        u16le(&mut out, 20); // version needed
        u16le(&mut out, 0x0800); // UTF-8 names
        u16le(&mut out, 0); // stored
        u16le(&mut out, DOS_TIME);
        u16le(&mut out, DOS_DATE);
        u32le(&mut out, crc);
        u32le(&mut out, len32(data.len()));
        u32le(&mut out, len32(data.len()));
        u16le(&mut out, len16(name.len()));
        u16le(&mut out, 0);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        // Central directory entry.
        u32le(&mut central, 0x0201_4b50);
        u16le(&mut central, (3 << 8) | 20); // made by: Unix, 2.0
        u16le(&mut central, 20);
        u16le(&mut central, 0x0800);
        u16le(&mut central, 0);
        u16le(&mut central, DOS_TIME);
        u16le(&mut central, DOS_DATE);
        u32le(&mut central, crc);
        u32le(&mut central, len32(data.len()));
        u32le(&mut central, len32(data.len()));
        u16le(&mut central, len16(name.len()));
        u16le(&mut central, 0); // extra
        u16le(&mut central, 0); // comment
        u16le(&mut central, 0); // disk
        u16le(&mut central, 0); // internal attributes
        u32le(&mut central, 0o100_644 << 16); // regular file, rw-r--r--
        u32le(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = len32(out.len());
    let cd_size = len32(central.len());
    out.extend_from_slice(&central);
    u32le(&mut out, 0x0605_4b50);
    u16le(&mut out, 0);
    u16le(&mut out, 0);
    u16le(&mut out, len16(files.len()));
    u16le(&mut out, len16(files.len()));
    u32le(&mut out, cd_size);
    u32le(&mut out, cd_offset);
    u16le(&mut out, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_known_values() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    #[test]
    fn zip_layout() {
        let z = stored_zip(&[("a/b.txt", b"hello")]);
        assert!(z.starts_with(&[0x50, 0x4b, 0x03, 0x04]));
        let eocd = z.len() - 22;
        assert_eq!(&z[eocd..eocd + 4], &[0x50, 0x4b, 0x05, 0x06]);
        assert!(SKILL.starts_with("---\nname: accord-plan-author\n"));
    }
}
