//! Source positions for editor and MCP diagnostics.
use crate::Problem;
use serde_json::Value;

/// Parse YAML into JSON; a syntax error becomes one positioned problem.
pub fn parse(yaml: &str) -> Result<Value, Problem> {
    match serde_saphyr::from_str::<Value>(yaml) {
        Ok(Value::Null) => Err(Problem::new("", "the document is empty")),
        Ok(v) => Ok(v),
        Err(e) => {
            let loc = e.location();
            let mut message = e.without_snippet().to_string();
            if let Some(i) = message.rfind(" at line ") {
                message.truncate(i);
            }
            Err(Problem {
                path: String::new(),
                message,
                line: loc.and_then(|l| usize::try_from(l.line()).ok()),
                column: loc.and_then(|l| usize::try_from(l.column()).ok()),
            })
        }
    }
}

// ---------------------------------------------------------------- locator

enum Seg {
    Key(String),
    Index(usize),
}

fn segments(path: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    for part in path.split('.').filter(|p| !p.is_empty()) {
        let mut rest = part;
        if let Some(i) = rest.find('[') {
            if i > 0 {
                out.push(Seg::Key(rest[..i].to_owned()));
            }
            rest = &rest[i..];
            while let Some(stripped) = rest.strip_prefix('[') {
                let Some(end) = stripped.find(']') else { break };
                if let Ok(n) = stripped[..end].parse() {
                    out.push(Seg::Index(n));
                }
                rest = &stripped[end + 1..];
            }
        } else {
            out.push(Seg::Key(rest.to_owned()));
        }
    }
    out
}

/// A line split into leading `- ` markers and content.
struct Line<'a> {
    dash_cols: Vec<usize>,
    col: usize,
    text: &'a str,
}

fn split_line(raw: &str) -> Option<Line<'_>> {
    let mut col = raw.len() - raw.trim_start_matches(' ').len();
    let mut rest = &raw[col..];
    let mut dash_cols = Vec::new();
    while rest == "-" || rest.starts_with("- ") {
        dash_cols.push(col);
        let after = rest[1..].trim_start_matches(' ');
        col += rest.len() - after.len();
        rest = after;
    }
    if (rest.is_empty() && dash_cols.is_empty()) || rest.starts_with('#') {
        return None;
    }
    Some(Line {
        dash_cols,
        col,
        text: rest,
    })
}

fn first_col(l: &Line<'_>) -> usize {
    l.dash_cols.first().copied().unwrap_or(l.col)
}

fn key_of(text: &str) -> Option<&str> {
    let (k, _) = text.split_once(':')?;
    Some(k.trim().trim_matches('"').trim_matches('\''))
}

/// Best-effort 1-based (line, column) of a problem path in block-style YAML;
/// falls back to the nearest ancestor that can be found.
pub fn locate(yaml: &str, path: &str) -> Option<(u32, u32)> {
    let lines: Vec<Option<Line<'_>>> = yaml.lines().map(split_line).collect();
    let segs = segments(path);
    if segs.is_empty() {
        return None;
    }
    let (mut lo, mut hi) = (0usize, lines.len());
    let mut found: Option<(usize, usize)> = None;
    // Column of content that belongs to the current node; children are
    // the lines in lo..hi at the smallest column greater than this.
    let mut owner_col: Option<usize> = None;
    let end_of = |from: usize, col: usize| -> usize {
        (from + 1..lines.len())
            .find(|&j| lines[j].as_ref().is_some_and(|l| first_col(l) <= col))
            .unwrap_or(lines.len())
    };
    for seg in segs {
        match seg {
            Seg::Key(key) => {
                // Candidate entries: a line whose content (after dashes) is at
                // the child column of this range.
                let child_col = (lo..hi)
                    .filter_map(|j| lines[j].as_ref())
                    .filter(|l| owner_col.is_none_or(|c| l.col > c || !l.dash_cols.is_empty()))
                    .map(|l| l.col)
                    .min();
                let Some(child_col) = child_col else { break };
                let hit = (lo..hi).find(|&j| {
                    lines[j]
                        .as_ref()
                        .is_some_and(|l| l.col == child_col && key_of(l.text) == Some(&key))
                });
                let Some(j) = hit else { break };
                found = Some((j, child_col));
                lo = j + 1;
                hi = end_of(j, child_col).min(hi.max(lo));
                owner_col = Some(child_col);
            }
            Seg::Index(n) => {
                let dash_col = (lo..hi)
                    .filter_map(|j| lines[j].as_ref())
                    .filter_map(|l| l.dash_cols.first().copied())
                    .min();
                let Some(dash_col) = dash_col else { break };
                let items: Vec<usize> = (lo..hi)
                    .filter(|&j| {
                        lines[j]
                            .as_ref()
                            .is_some_and(|l| l.dash_cols.first() == Some(&dash_col))
                    })
                    .collect();
                let Some(&j) = items.get(n) else { break };
                found = Some((j, dash_col));
                hi = end_of(j, dash_col).min(hi);
                lo = j;
                owner_col = Some(dash_col);
            }
        }
    }
    found
        .and_then(|(line, col)| Some((u32::try_from(line + 1).ok()?, u32::try_from(col + 1).ok()?)))
}
