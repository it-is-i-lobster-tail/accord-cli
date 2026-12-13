//! Targeted text edits of plan YAML that keep the rest of the file —
//! comments, spacing, key order — as it was, a flow-style YAML emitter for
//! inserted values, and a unified diff.
//!
//! The editor understands the layouts plan files are written in: a
//! top-level block `phases:` list whose items are block mappings or
//! single-line flow mappings, and under a phase a block or single-line flow
//! `outputs` / `inputs` / `handoff` / `talk_to`. Anything else returns
//! `None`, and the caller falls back to re-serialising (losing comments).

use serde_json::Value;

/// One insertion under a phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Insert {
    /// A `key: value` entry of the mapping under `key` (`outputs`).
    MapEntry {
        /// The phase's key (`outputs`).
        key: String,
        /// The entry's key (field name).
        name: String,
        /// The entry's value, as flow YAML.
        value: String,
    },
    /// An item of the sequence under `key` (`inputs`, `handoff`,
    /// `talk_to`).
    ListItem {
        /// The phase's key.
        key: String,
        /// The item, as flow YAML.
        item: String,
    },
}

impl Insert {
    fn key(&self) -> &str {
        match self {
            Insert::MapEntry { key, .. } | Insert::ListItem { key, .. } => key,
        }
    }

    /// The value written when the key is absent, as flow YAML.
    fn whole_flow(&self) -> String {
        match self {
            Insert::MapEntry { name, value, .. } => format!("{{{name}: {value}}}"),
            Insert::ListItem { item, .. } => format!("[{item}]"),
        }
    }

    /// The child line (without indent) of a block collection.
    fn child(&self, list_dash: bool) -> String {
        match self {
            Insert::MapEntry { name, value, .. } => format!("{name}: {value}"),
            Insert::ListItem { item, .. } => {
                if list_dash {
                    format!("- {item}")
                } else {
                    item.clone()
                }
            }
        }
    }
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank_or_comment(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with('#')
}

/// `line` without a trailing comment (a `#` preceded by whitespace and not
/// inside quotes), right-trimmed.
fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    let (mut sq, mut dq) = (false, false);
    for i in 0..b.len() {
        match b[i] {
            b'\'' if !dq => sq = !sq,
            b'"' if !sq => dq = !dq,
            b'#' if !sq && !dq && (i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\t') => {
                return line[..i].trim_end();
            }
            _ => {}
        }
    }
    line.trim_end()
}

/// The value after `key:` on `content` (which starts at the key), comment
/// stripped; `None` when `content` is not that key.
fn key_value<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let rest = content.strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    Some(strip_comment(rest).trim())
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_owned()
    } else {
        s.to_owned()
    }
}

struct Item {
    /// First line (the `- ` line).
    start: usize,
    /// One past the last line.
    end: usize,
    /// Column of the item's keys.
    key_indent: usize,
    /// The single-line flow mapping on the dash line, if the item is one.
    flow: bool,
}

/// The items of the top-level `phases:` block list.
fn phase_items(lines: &[&str]) -> Option<Vec<Item>> {
    let start = lines
        .iter()
        .position(|l| indent_of(l) == 0 && key_value(l, "phases").is_some_and(str::is_empty))?;
    let mut end = lines.len();
    for (i, l) in lines.iter().enumerate().skip(start + 1) {
        if !is_blank_or_comment(l) && indent_of(l) == 0 && !l.starts_with('-') {
            end = i;
            break;
        }
    }
    let mut dash_indent: Option<usize> = None;
    let mut starts = Vec::new();
    for (i, l) in lines.iter().enumerate().take(end).skip(start + 1) {
        if is_blank_or_comment(l) {
            continue;
        }
        let ind = indent_of(l);
        let content = &l[ind..];
        if content == "-" || content.starts_with("- ") {
            match dash_indent {
                None => {
                    dash_indent = Some(ind);
                    starts.push(i);
                }
                Some(d) if d == ind => starts.push(i),
                Some(d) if ind < d => return None,
                Some(_) => {}
            }
        } else if dash_indent.is_none_or(|d| ind <= d) {
            return None;
        }
    }
    let d = dash_indent?;
    let mut items = Vec::new();
    for (n, s) in starts.iter().enumerate() {
        let e = starts.get(n + 1).copied().unwrap_or(end);
        let first = &lines[*s][d..];
        let after = first.strip_prefix('-').unwrap_or(first);
        let gap = after.len() - after.trim_start().len();
        let key_indent = d + 1 + gap.max(1);
        let rest = strip_comment(after).trim();
        let flow = rest.starts_with('{');
        if flow && !rest.ends_with('}') {
            return None;
        }
        items.push(Item {
            start: *s,
            end: e,
            key_indent,
            flow,
        });
    }
    Some(items)
}

/// The content of `line` at the item's key column (the dash line's text
/// after `- `), or `None` when the line is not a key line of the item.
fn key_content<'a>(item: &Item, i: usize, line: &'a str) -> Option<&'a str> {
    if i == item.start {
        return line.get(item.key_indent..);
    }
    (indent_of(line) == item.key_indent && !is_blank_or_comment(line))
        .then(|| &line[item.key_indent..])
}

fn item_id(item: &Item, lines: &[&str]) -> Option<String> {
    if item.flow {
        let text = strip_comment(&lines[item.start][item.key_indent..]);
        let v: Value = serde_saphyr::from_str(text).ok()?;
        return v.get("id").and_then(Value::as_str).map(str::to_owned);
    }
    (item.start..item.end).find_map(|i| {
        key_content(item, i, lines[i])
            .and_then(|c| key_value(c, "id"))
            .map(unquote)
    })
}

/// Inserts `edit` under the phase with `phase_id`, or `None` when the
/// layout is not one this editor understands.
fn insert_one(text: &str, phase_id: &str, edit: &Insert) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let items = phase_items(&lines)?;
    let item = items
        .iter()
        .find(|it| item_id(it, &lines).as_deref() == Some(phase_id))?;
    let key = edit.key();
    let mut out: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();

    if item.flow {
        let line = lines[item.start];
        let body = strip_comment(line);
        let v: Value = serde_saphyr::from_str(&body[item.key_indent..]).ok()?;
        if v.get(key).is_some() {
            return None;
        }
        let close = body.rfind('}')?;
        let inner_empty = body[..close].trim_end().ends_with('{');
        let sep = if inner_empty { "" } else { ", " };
        out[item.start] = format!(
            "{}{sep}{key}: {}{}",
            body[..close].trim_end(),
            edit.whole_flow(),
            &line[close..]
        );
        return Some(join(&out, text));
    }

    let key_line = (item.start..item.end)
        .find(|&i| key_content(item, i, lines[i]).is_some_and(|c| key_value(c, key).is_some()));
    match key_line {
        Some(k) => {
            let content = key_content(item, k, lines[k])?;
            let value = key_value(content, key)?;
            if value.is_empty() {
                // Block collection (or null): children follow.
                let mut last = k;
                let mut child_indent: Option<(usize, bool)> = None;
                for (i, l) in lines.iter().enumerate().take(item.end).skip(k + 1) {
                    if is_blank_or_comment(l) {
                        continue;
                    }
                    let ind = indent_of(l);
                    let dash = l[ind..].starts_with("- ") || &l[ind..] == "-";
                    if ind > item.key_indent || (ind == item.key_indent && dash) {
                        if child_indent.is_none() {
                            child_indent = Some((ind, dash));
                        }
                        last = i;
                    } else {
                        break;
                    }
                }
                let list = matches!(edit, Insert::ListItem { .. });
                let (ci, dash) = child_indent.unwrap_or((item.key_indent + 2, list));
                if list != dash {
                    return None;
                }
                out.insert(last + 1, format!("{}{}", " ".repeat(ci), edit.child(dash)));
                Some(join(&out, text))
            } else {
                let (open, close) = match edit {
                    Insert::MapEntry { .. } => ('{', '}'),
                    Insert::ListItem { .. } => ('[', ']'),
                };
                if !(value.starts_with(open) && value.ends_with(close)) {
                    return None;
                }
                let line = lines[k];
                let body = strip_comment(line);
                let pos = body.rfind(close)?;
                let inner = body[..pos].trim_end();
                let piece = match edit {
                    Insert::MapEntry { name, value, .. } => format!("{name}: {value}"),
                    Insert::ListItem { item, .. } => item.clone(),
                };
                let sep = if inner.ends_with(open) { "" } else { ", " };
                out[k] = format!("{inner}{sep}{piece}{}", &line[pos..]);
                Some(join(&out, text))
            }
        }
        None => {
            // Append the key at the end of the item's own lines.
            let last = (item.start..item.end).rev().find(|&i| {
                !is_blank_or_comment(lines[i])
                    && (i == item.start || indent_of(lines[i]) >= item.key_indent)
            })?;
            let ki = " ".repeat(item.key_indent);
            let list = matches!(edit, Insert::ListItem { .. });
            let new = [format!("{ki}{key}:"), format!("{ki}  {}", edit.child(list))];
            for (n, l) in new.into_iter().enumerate() {
                out.insert(last + 1 + n, l);
            }
            Some(join(&out, text))
        }
    }
}

fn join(lines: &[String], original: &str) -> String {
    let mut s = lines.join("\n");
    if original.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// Applies `edits` (phase id, insertion) in order; `None` as soon as one
/// cannot be applied.
pub(crate) fn apply(text: &str, edits: &[(String, Insert)]) -> Option<String> {
    let mut t = text.to_owned();
    for (phase, e) in edits {
        t = insert_one(&t, phase, e)?;
    }
    Some(t)
}

// ------------------------------------------------------------ flow YAML

const RESERVED: &[&str] = &[
    "true", "false", "null", "~", "yes", "no", "on", "off", "y", "n",
];

fn plain_ok(s: &str) -> bool {
    let first_ok = s
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    first_ok
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
        && !RESERVED.contains(&s.to_ascii_lowercase().as_str())
}

/// `v` as one line of flow YAML: maps `{k: v}` (key `type` first, then
/// sorted), sequences `[a, b]`, strings plain when unambiguous else
/// double-quoted (JSON escapes are valid YAML).
pub(crate) fn to_flow(v: &Value) -> String {
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            if plain_ok(s) {
                s.clone()
            } else {
                serde_json::to_string(s).unwrap_or_else(|_| format!("{s:?}"))
            }
        }
        Value::Array(a) => format!("[{}]", a.iter().map(to_flow).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort_by_key(|k| (k.as_str() != "type", k.as_str()));
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    let key = if plain_ok(k) {
                        (*k).clone()
                    } else {
                        serde_json::to_string(k).unwrap_or_default()
                    };
                    format!("{key}: {}", to_flow(&m[k.as_str()]))
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

// ------------------------------------------------------------ diff

/// The most lines either side may have for a line-by-line diff; past it the
/// diff shows the whole file replaced.
const MAX_DIFF_LINES: usize = 5000;

/// A unified diff (3 lines of context) from `old` to `new`, with headers
/// `--- old_name` / `+++ new_name`. Empty when the texts are equal.
pub fn unified_diff(old: &str, new: &str, old_name: &str, new_name: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let ops = diff_ops(&a, &b);
    let mut out = format!("--- {old_name}\n+++ {new_name}\n");
    const CTX: usize = 3;
    // Positions of changes in `ops`.
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, o)| !matches!(o, Op::Same(..)))
        .map(|(i, _)| i)
        .collect();
    let mut i = 0;
    while i < changed.len() {
        let start = changed[i].saturating_sub(CTX);
        let mut end = changed[i];
        let mut j = i;
        while j + 1 < changed.len() && changed[j + 1] <= end + 2 * CTX + 1 {
            j += 1;
            end = changed[j];
        }
        let end = (end + CTX + 1).min(ops.len());
        let (mut a0, mut b0) = (None, None);
        let (mut na, mut nb) = (0usize, 0usize);
        let mut body = String::new();
        for op in &ops[start..end] {
            match op {
                Op::Same(x, y) => {
                    a0.get_or_insert(*x);
                    b0.get_or_insert(*y);
                    na += 1;
                    nb += 1;
                    body.push_str(&format!(" {}\n", a[*x]));
                }
                Op::Del(x, y) => {
                    a0.get_or_insert(*x);
                    b0.get_or_insert(*y);
                    na += 1;
                    body.push_str(&format!("-{}\n", a[*x]));
                }
                Op::Add(x, y) => {
                    a0.get_or_insert(*x);
                    b0.get_or_insert(*y);
                    nb += 1;
                    body.push_str(&format!("+{}\n", b[*y]));
                }
            }
        }
        let fmt = |s: Option<usize>, n: usize| {
            let s = s.unwrap_or(0);
            if n == 0 {
                format!("{s},0")
            } else {
                format!("{},{n}", s + 1)
            }
        };
        out.push_str(&format!("@@ -{} +{} @@\n", fmt(a0, na), fmt(b0, nb)));
        out.push_str(&body);
        i = j + 1;
    }
    out
}

/// A diff operation with the positions in `a` and `b` it applies at.
enum Op {
    Same(usize, usize),
    Del(usize, usize),
    Add(usize, usize),
}

fn diff_ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    if a.len() > MAX_DIFF_LINES || b.len() > MAX_DIFF_LINES {
        let mut v: Vec<Op> = (0..a.len()).map(|i| Op::Del(i, 0)).collect();
        v.extend((0..b.len()).map(|j| Op::Add(a.len(), j)));
        return v;
    }
    // Trim the common prefix and suffix, LCS on the middle.
    let mut p = 0;
    while p < a.len() && p < b.len() && a[p] == b[p] {
        p += 1;
    }
    let mut s = 0;
    while s < a.len() - p && s < b.len() - p && a[a.len() - 1 - s] == b[b.len() - 1 - s] {
        s += 1;
    }
    let (ma, mb) = (&a[p..a.len() - s], &b[p..b.len() - s]);
    let (n, m) = (ma.len(), mb.len());
    let mut t = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i * (m + 1) + j] = if ma[i] == mb[j] {
                t[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                t[(i + 1) * (m + 1) + j].max(t[i * (m + 1) + j + 1])
            };
        }
    }
    let mut ops: Vec<Op> = (0..p).map(|i| Op::Same(i, i)).collect();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && ma[i] == mb[j] {
            ops.push(Op::Same(p + i, p + j));
            i += 1;
            j += 1;
        } else if j < m && (i == n || t[i * (m + 1) + j + 1] >= t[(i + 1) * (m + 1) + j]) {
            ops.push(Op::Add(p + i, p + j));
            j += 1;
        } else {
            ops.push(Op::Del(p + i, p + j));
            i += 1;
        }
    }
    for k in 0..s {
        ops.push(Op::Same(a.len() - s + k, b.len() - s + k));
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "\
version: 1   # format
name: t
# The phases.
phases:
  - id: design      # first
    kind: design
    agent: a
    outputs:
      risk: {type: bool}   # keep me

  - id: implement
    kind: implement
    agent: a
    inputs: [objective, design]
  - {id: verify, kind: verify, agent: a}
# trailing comment
acceptance: none
";

    fn out(name: &str, value: &str) -> Insert {
        Insert::MapEntry {
            key: "outputs".into(),
            name: name.into(),
            value: value.into(),
        }
    }

    fn item(key: &str, item: &str) -> Insert {
        Insert::ListItem {
            key: key.into(),
            item: item.into(),
        }
    }

    #[test]
    fn inserts_into_block_flow_and_absent_keys() {
        let t = apply(
            PLAN,
            &[
                ("design".into(), out("level", "{type: int}")),
                ("implement".into(), item("inputs", "design.level")),
                ("implement".into(), item("talk_to", "{phase: design}")),
                ("verify".into(), item("inputs", "implement.head")),
            ],
        )
        .unwrap();
        assert!(
            t.contains("      risk: {type: bool}   # keep me\n      level: {type: int}\n"),
            "{t}"
        );
        assert!(
            t.contains("    inputs: [objective, design, design.level]\n"),
            "{t}"
        );
        assert!(t.contains("    inputs: [objective, design, design.level]\n    talk_to:\n      - {phase: design}\n"), "{t}");
        assert!(
            t.contains("  - {id: verify, kind: verify, agent: a, inputs: [implement.head]}\n"),
            "{t}"
        );
        assert!(
            t.contains("# trailing comment") && t.contains("# first") && t.contains("# format")
        );
        let v: Value = serde_saphyr::from_str(&t).unwrap();
        assert_eq!(v["phases"][0]["outputs"]["level"]["type"], "int");
    }

    #[test]
    fn block_lists_and_dashes_at_key_indent() {
        let y = "phases:\n- id: a\n  inputs:\n  - objective\n  - criteria\n  kind: x\n";
        let t = apply(y, &[("a".into(), item("inputs", "b.c"))]).unwrap();
        assert_eq!(
            t,
            "phases:\n- id: a\n  inputs:\n  - objective\n  - criteria\n  - b.c\n  kind: x\n"
        );
        // A null key gets an indented child.
        let y = "phases:\n  - id: a\n    outputs:\n    kind: x\n";
        let t = apply(y, &[("a".into(), out("f", "{type: bool}"))]).unwrap();
        assert_eq!(
            t,
            "phases:\n  - id: a\n    outputs:\n      f: {type: bool}\n    kind: x\n"
        );
    }

    #[test]
    fn unknown_layouts_give_up() {
        assert!(apply("phases: [{id: a}]\n", &[("a".into(), item("inputs", "x"))]).is_none());
        let y = "phases:\n  - {id: a,\n     kind: x}\n";
        assert!(apply(y, &[("a".into(), item("inputs", "x"))]).is_none());
        let y = "phases:\n  - {id: a, inputs: [x]}\n";
        assert!(apply(y, &[("a".into(), item("inputs", "y"))]).is_none());
        assert!(apply(PLAN, &[("nope".into(), item("inputs", "y"))]).is_none());
    }

    #[test]
    fn flow_values() {
        let v = serde_json::json!({"values": ["low", "a b", "true"], "type": "enum", "description": "Risk: #1"});
        assert_eq!(
            to_flow(&v),
            "{type: enum, description: \"Risk: #1\", values: [low, \"a b\", \"true\"]}"
        );
        assert_eq!(
            to_flow(&serde_json::json!({"max": 2.5, "x": null})),
            "{max: 2.5, x: null}"
        );
    }

    #[test]
    fn diff_hunks() {
        let a = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
        let b = "a\nb\nc\nd\nX\ne\nf\ng\nh\ni\nj\n";
        let d = unified_diff(a, b, "a/p.yaml", "b/p.yaml");
        assert_eq!(
            d,
            "--- a/p.yaml\n+++ b/p.yaml\n@@ -2,6 +2,7 @@\n b\n c\n d\n+X\n e\n f\n g\n"
        );
        assert_eq!(unified_diff(a, a, "x", "y"), "");
        let d = unified_diff("", "new\n", "x", "y");
        assert!(d.contains("@@ -0,0 +1,1 @@\n+new\n"), "{d}");
    }
}
