//! A small line-based unified diff (LCS), for [`MemoryBackend`](crate::MemoryBackend).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Same(usize, usize),
    Del(usize),
    Add(usize),
}

fn ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    // Trim common prefix/suffix, then LCS table on the middle.
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (n, m) = (am.len(), bm.len());
    let mut t = vec![0u32; (n + 1) * (m + 1)];
    let idx = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[idx(i, j)] = if am[i] == bm[j] {
                t[idx(i + 1, j + 1)] + 1
            } else {
                t[idx(i + 1, j)].max(t[idx(i, j + 1)])
            };
        }
    }
    let mut out: Vec<Op> = (0..pre).map(|i| Op::Same(i, i)).collect();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && am[i] == bm[j] {
            out.push(Op::Same(pre + i, pre + j));
            i += 1;
            j += 1;
        } else if i < n && (j == m || t[idx(i + 1, j)] >= t[idx(i, j + 1)]) {
            out.push(Op::Del(pre + i));
            i += 1;
        } else {
            out.push(Op::Add(pre + j));
            j += 1;
        }
    }
    for k in 0..suf {
        out.push(Op::Same(a.len() - suf + k, b.len() - suf + k));
    }
    out
}

/// Unified diff of one file with `context` lines around changes. Empty when
/// the contents are equal. `None` content means the file is absent.
pub fn unified(path: &str, old: Option<&str>, new: Option<&str>, context: usize) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.map(|s| s.lines().collect()).unwrap_or_default();
    let b: Vec<&str> = new.map(|s| s.lines().collect()).unwrap_or_default();
    let mut out = format!("diff --git a/{path} b/{path}\n");
    match (old, new) {
        (None, _) => out.push_str("new file\n--- /dev/null\n"),
        _ => out.push_str(&format!("--- a/{path}\n")),
    }
    match new {
        None => out.push_str("+++ /dev/null\n"),
        Some(_) => out.push_str(&format!("+++ b/{path}\n")),
    }
    let ops = ops(&a, &b);
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, o)| !matches!(o, Op::Same(..)))
        .map(|(k, _)| k)
        .collect();
    let mut k = 0;
    while k < changed.len() {
        let start = changed[k].saturating_sub(context);
        let mut end = changed[k];
        while k < changed.len() && changed[k] <= end + 2 * context + 1 {
            end = changed[k];
            k += 1;
        }
        let end = (end + context + 1).min(ops.len());
        let hunk = &ops[start..end];
        let (mut a0, mut b0) = (None, None);
        let (mut alen, mut blen) = (0, 0);
        for op in hunk {
            match *op {
                Op::Same(i, j) => {
                    a0.get_or_insert(i);
                    b0.get_or_insert(j);
                    alen += 1;
                    blen += 1;
                }
                Op::Del(i) => {
                    a0.get_or_insert(i);
                    alen += 1;
                }
                Op::Add(j) => {
                    b0.get_or_insert(j);
                    blen += 1;
                }
            }
        }
        let a_start = if alen == 0 { 0 } else { a0.unwrap_or(0) + 1 };
        let b_start = if blen == 0 { 0 } else { b0.unwrap_or(0) + 1 };
        out.push_str(&format!("@@ -{a_start},{alen} +{b_start},{blen} @@\n"));
        for op in hunk {
            match *op {
                Op::Same(i, _) => out.push_str(&format!(" {}\n", a[i])),
                Op::Del(i) => out.push_str(&format!("-{}\n", a[i])),
                Op::Add(j) => out.push_str(&format!("+{}\n", b[j])),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_change() {
        let d = unified("f", Some("a\nb\nc\n"), Some("a\nB\nc\n"), 3);
        assert!(d.contains("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"), "{d}");
    }

    #[test]
    fn new_and_deleted() {
        let d = unified("f", None, Some("x\n"), 3);
        assert!(
            d.contains("--- /dev/null") && d.contains("@@ -0,0 +1,1 @@\n+x\n"),
            "{d}"
        );
        let d = unified("f", Some("x\n"), None, 3);
        assert!(d.contains("+++ /dev/null") && d.contains("-x\n"), "{d}");
        assert_eq!(unified("f", Some("x"), Some("x"), 3), "");
    }

    #[test]
    fn separate_hunks() {
        let old: String = (0..30).map(|i| format!("line{i}\n")).collect();
        let new = old
            .replace("line2\n", "two\n")
            .replace("line25\n", "twenty-five\n");
        let d = unified("f", Some(&old), Some(&new), 3);
        assert_eq!(d.matches("@@ ").count(), 2, "{d}");
    }
}
