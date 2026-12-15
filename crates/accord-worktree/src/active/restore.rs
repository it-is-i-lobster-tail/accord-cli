use super::*;

// Git's --stdin-paths accepts C-quoted pathnames. Octal escapes preserve
// every filesystem byte, including newlines in the private staging path.
fn import_paths(path: &Path, list: &mut Vec<u8>) -> Result<()> {
    list.push(b'"');
    for byte in path.as_os_str().as_bytes() {
        write!(list, "\\{byte:03o}").map_err(io)?;
    }
    list.extend_from_slice(b"\"\n");
    Ok(())
}

fn import(
    dir: &Path,
    scratch: &Path,
    objdir: &Path,
    objects: &BTreeMap<String, String>,
) -> Result<()> {
    let mut groups = BTreeMap::new();
    for (id, kind) in objects {
        git::oid(id)?;
        if !matches!(kind.as_str(), "blob" | "tree" | "commit") {
            return Err(invalid("unsupported recovery object type"));
        }
        groups.entry(kind).or_insert_with(Vec::new).push(id);
    }
    for (kind, ids) in groups {
        let mut pending = ids.as_slice();
        while !pending.is_empty() {
            let staging = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(scratch)
                .map_err(io)?;
            let mut paths = Vec::new();
            let mut staged_bytes = 0;
            let mut count = 0;
            for &id in pending.iter().take(512) {
                let bytes = read_regular(&objdir.join(id), MAX_FILE)?;
                let path = staging.path().join(id);
                staged_bytes += bytes.len();
                private_write(&path, &bytes)?;
                import_paths(&path, &mut paths)?;
                count += 1;
                if staged_bytes >= 512 * 1024 * 1024 {
                    break;
                }
            }
            let (group, rest) = pending.split_at(count);
            pending = rest;
            let hashes = git::run(
                dir,
                &[
                    "hash-object",
                    "-w",
                    "--no-filters",
                    "-t",
                    kind,
                    "--stdin-paths",
                ],
                Some(&paths),
            )?;
            if !git::utf8(&hashes)?
                .lines()
                .eq(group.iter().map(|id| id.as_str()))
            {
                return Err(invalid("Git object checksum mismatch during batch import"));
            }
        }
    }
    Ok(())
}

fn overlay(
    head: &Index,
    m: &Manifest,
    owned: BTreeSet<String>,
) -> Result<(Index, BTreeMap<String, Stage>)> {
    let mut index = head.clone();
    let mut files: BTreeMap<_, _> = head
        .iter()
        .map(|(n, s)| (n.clone(), s[0].clone()))
        .collect();
    let known: BTreeSet<_> = head.values().flatten().map(|s| s.id.as_str()).collect();
    let mut expected = owned;
    let mut check = |s: &Stage| -> Result<()> {
        git::oid(&s.id)?;
        if !matches!(s.mode, 0o100644 | 0o100755) {
            return Err(invalid("invalid snapshot file mode"));
        }
        if !known.contains(s.id.as_str()) {
            if m.objects.get(&s.id).map(String::as_str) != Some("blob") {
                return Err(invalid("missing recovery file blob"));
            }
            expected.insert(s.id.clone());
        }
        Ok(())
    };
    for (n, stages) in &m.index {
        git::path(n)?;
        let mut last = None;
        for s in stages {
            check(s)?;
            if s.stage > 3
                || last.is_some_and(|l| l >= s.stage)
                || (s.stage == 0 && stages.len() != 1)
            {
                return Err(invalid("invalid recovery index stages"));
            }
            last = Some(s.stage);
        }
        if stages.is_empty() {
            index.remove(n);
        } else {
            index.insert(n.clone(), stages.clone());
        }
    }
    for (n, s) in &m.work {
        git::path(n)?;
        if let Some(s) = s {
            check(s)?;
            if s.stage != 0 {
                return Err(invalid("working file has an invalid stage"));
            }
            files.insert(n.clone(), s.clone());
        } else {
            files.remove(n);
        }
    }
    if expected != m.objects.keys().cloned().collect() {
        return Err(invalid(
            "recovery objects differ from pinned histories and active changes",
        ));
    }
    let untracked: BTreeSet<_> = files
        .keys()
        .filter(|n| !index.contains_key(*n))
        .map(PathBuf::from)
        .collect();
    if untracked != m.spec.untracked.iter().cloned().collect() {
        return Err(invalid(
            "working files differ from the approved untracked selection",
        ));
    }
    if m.spec.merge_tips.is_empty() != (m.merge_message.is_none())
        || (m.merge_message.is_none() && m.merge_mode.is_some())
        || m.merge_mode
            .as_deref()
            .is_some_and(|s| !matches!(s.trim_end_matches('\n'), "" | "no-ff"))
    {
        return Err(invalid("inconsistent recovery merge metadata"));
    }
    Ok((index, files))
}

fn populate(
    dir: &Path,
    scratch: &Path,
    index: &Index,
    files: &BTreeMap<String, Stage>,
    m: &Manifest,
) -> Result<()> {
    // No checkout, smudge, clean or external diff program runs. Start with
    // an empty index and replay the individual index stages as file data.
    git::run(dir, &["read-tree", "--empty"], None)?;
    let mut entries = Vec::new();
    for (name, stages) in index {
        for s in stages {
            write!(
                &mut entries,
                "{:o} {} {}\t{}\0",
                s.mode, s.id, s.stage, name
            )
            .map_err(io)?;
        }
    }
    git::run(dir, &["update-index", "-z", "--index-info"], Some(&entries))?;
    if git::index(dir)? != *index {
        return Err(invalid("restored index differs from the snapshot"));
    }
    let mut paths = BTreeMap::new();
    for (name, s) in files {
        paths
            .entry(s.id.as_str())
            .or_insert_with(Vec::new)
            .push((name, s.mode));
    }
    git::objects(dir, scratch, paths.keys().copied(), |id, kind, bytes| {
        if kind != "blob" {
            return Err(invalid("working file requires a blob"));
        }
        for &(name, mode) in &paths[id] {
            let p = dir.join(name);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).map_err(io)?;
            }
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(mode & 0o777)
                .open(&p)
                .map_err(io)?;
            f.write_all(bytes).map_err(io)?;
            f.set_permissions(fs::Permissions::from_mode(mode & 0o777))
                .map_err(io)?;
        }
        Ok(())
    })?;
    if let Some(msg) = &m.merge_message {
        let private = resolve_git_path(dir, "--absolute-git-dir")?;
        let heads = format!("{}\n", m.spec.merge_tips.join("\n"));
        private_write(&private.join("MERGE_MSG"), msg.as_bytes())?;
        if let Some(mode) = &m.merge_mode {
            private_write(&private.join("MERGE_MODE"), mode.as_bytes())?;
        }
        private_write(&private.join("MERGE_HEAD"), heads.as_bytes())?;
    }
    Ok(())
}

/// Restore into an absent managed path and branch in a separately granted
/// disposable base repository. Verify payloads in quarantine before adding
/// objects or creating a branch in the target. No refs in the source change.
pub fn restore(
    home: &Path,
    repo: &Path,
    worktree: &Path,
    spec: &Spec,
    source: &Path,
) -> Result<()> {
    let root = trust::require(home, repo).map_err(gate)?;
    trust::check_worktree_location(home, worktree).map_err(gate)?;
    storage::check(source).map_err(gate)?;
    if !source.symlink_metadata().map_err(io)?.is_dir() {
        return Err(invalid("expected recovery directory"));
    }
    for e in fs::read_dir(source).map_err(io)? {
        let name = e.map_err(io)?.file_name();
        if name != "objects" && name != "manifest.json" {
            return Err(invalid("unexpected recovery directory entry"));
        }
    }
    let m: Manifest =
        serde_json::from_slice(&read_regular(&source.join("manifest.json"), MAX_MANIFEST)?)
            .map_err(|e| invalid(format!("invalid active work manifest: {e}")))?;
    if m.version != 1 || m.spec != *spec {
        return Err(invalid("active work pins do not match the restore request"));
    }
    let objdir = source.join("objects");
    if !objdir.symlink_metadata().map_err(io)?.is_dir() {
        return Err(invalid("invalid recovery object directory"));
    }
    let stored: BTreeSet<_> = fs::read_dir(&objdir)
        .map_err(io)?
        .map(|e| e.map(|e| e.file_name()).map_err(io))
        .collect::<Result<_>>()?;
    if !stored
        .iter()
        .map(|s| s.to_str())
        .eq(m.objects.keys().map(|id| Some(id.as_str())))
    {
        return Err(invalid("unexpected or missing recovery object files"));
    }
    check_spec(&root, spec)?;
    check_checkout(&root)?;
    let target = origin(&root)?;
    if target.common == m.origin.common || (target.dev, target.ino) == (m.origin.dev, m.origin.ino)
    {
        return Err(invalid("restore requires a separate disposable repository"));
    }
    if worktree.symlink_metadata().is_ok() {
        return Err(invalid("restore target worktree already exists"));
    }
    let reference = format!("refs/heads/{}", spec.branch);
    if !git::string(&root, &["for-each-ref", "--format=%(refname)", &reference])?.is_empty() {
        return Err(invalid("restore target branch already exists"));
    }
    for base in &spec.bases {
        if git::string(&root, &["cat-file", "-t", base])
            .ok()
            .as_deref()
            != Some("commit")
        {
            return Err(invalid(format!("missing external base {base}")));
        }
    }
    // Keep quarantine on the verified local storage selected by the owner.
    let quarantine = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(home.canonicalize().map_err(io)?)
        .map_err(io)?;
    let format = format!(
        "--object-format={}",
        git::string(&root, &["rev-parse", "--show-object-format"])?
    );
    git::run(
        quarantine.path(),
        &["init", "-q", "--bare", "--template=", &format],
        None,
    )?;
    let objects = target.common.join("objects").canonicalize().map_err(io)?;
    let object_path = git::strpath(&objects)?;
    if object_path.contains(['\n', '\r']) {
        return Err(invalid("unsupported target object path"));
    }
    private_write(
        &quarantine.path().join("objects/info/alternates"),
        format!("{object_path}\n").as_bytes(),
    )?;
    import(quarantine.path(), quarantine.path(), &objdir, &m.objects)?;
    let owned = git::check_history(quarantine.path(), spec)?;
    let head = git::tree(quarantine.path(), &spec.tip)?;
    let (index, files) = overlay(&head, &m, owned)?;
    // Import the verified bytes, checking the object IDs again on the way
    // into the target. Only the newly created branch and worktree are used.
    import(&root, quarantine.path(), &objdir, &m.objects)?;
    let path = git::strpath(worktree)?;
    if let Some(parent) = worktree.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    // Reserve the directory exclusively before Git, which would otherwise
    // accept and populate an existing empty directory.
    private_dir(worktree)?;
    if let Err(e) = git::run(
        &root,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "-b",
            &spec.branch,
            "--",
            path,
            &spec.tip,
        ],
        None,
    ) {
        let _ = fs::remove_dir(worktree);
        return Err(e);
    }
    let result = trust::require_worktree(home, &root, worktree)
        .map_err(gate)
        .and_then(|verified| populate(&verified, quarantine.path(), &index, &files, &m));
    if result.is_err()
        && git::run(&root, &["worktree", "remove", "--force", "--", path], None).is_ok()
    {
        let _ = git::run(&root, &["update-ref", "-d", &reference, &spec.tip], None);
    }
    result
}
