//! Ad-hoc attribution probe.
//!
//! Temporary: this exists to find out which sub-step dominates before changing
//! anything. It is not part of the ruler's registry, because it measures steps in
//! isolation and the whole point of the `session.commit` case is that isolated
//! steps do not add up to the whole.
//!
//! Run with `feather-bench --probe`.

pub fn probe(root: &std::path::Path) {
    use std::time::Instant;

    let dir = root.join("probe-session");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.join("home");
    let cwd = dir.join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();

    let mut session = feather_core::session::Session::new(&home, &cwd).unwrap();
    for i in 0..60 {
        session
            .push(feather_core::message::Message::user_text(format!(
                "msg {i}"
            )))
            .unwrap();
    }
    // Warm so one-time opens are excluded.
    session
        .push(feather_core::message::Message::user_text("warm"))
        .unwrap();
    let warm = Instant::now();
    session.commit_turn().unwrap();
    println!("warm commit: {:.2} ms", warm.elapsed().as_secs_f64() * 1e3);

    let sdir = session.dir().to_path_buf();

    // (b2/d2) the same two steps on a *hot* instance. The per-round numbers
    // above build a fresh `FileSnapshots` each time, so they include whatever
    // the store open costs; these two answer "what does the step itself cost
    // once the handle is warm", which is the situation inside `commit_turn`
    // after the first turn.
    let hot = feather_core::file_snapshots::FileSnapshots::new(&sdir);
    let t = Instant::now();
    let hot_tracked = hot.tracked_paths().unwrap_or_default();
    println!(
        "hot tracked_paths: {:.2} ms ({} paths)",
        t.elapsed().as_secs_f64() * 1e3,
        hot_tracked.len()
    );
    let t = Instant::now();
    hot.commit(9000).unwrap();
    println!("hot commit: {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    for round in 0..3u64 {
        session
            .push(feather_core::message::Message::user_text(format!(
                "round {round}"
            )))
            .unwrap();

        // (a) the compaction scan over all messages
        let t = Instant::now();
        let (_, writes) = feather_core::compaction::file_ops(session.messages());
        let d_fileops = t.elapsed();

        // (b) reading the tracked-path list
        let t = Instant::now();
        let tracked = feather_core::file_snapshots::FileSnapshots::new(&sdir)
            .tracked_paths()
            .unwrap_or_default();
        let d_tracked = t.elapsed();

        // (c) the checkpoint precheck (pure fs)
        let t = Instant::now();
        let checkpoints = feather_core::gitckpt::GitCheckpoints::open(&cwd);
        let precheck = checkpoints.precheck(&sdir, &[]);
        let d_precheck = t.elapsed();

        // (d) the file-snapshot commit
        let t = Instant::now();
        feather_core::file_snapshots::FileSnapshots::new(&sdir)
            .commit(1000 + round)
            .unwrap();
        let d_fscommit = t.elapsed();

        // (e) the message snapshot
        let t = Instant::now();
        let hashes: Vec<u64> = session
            .messages()
            .iter()
            .map(|m| feather_core::message::json_hash(m).unwrap())
            .collect();
        let _ = session
            .snapshots()
            .unwrap()
            .snapshot_reusing(
                2000 + round,
                session.messages(),
                &hashes,
                &Default::default(),
            )
            .unwrap();
        let d_snap = t.elapsed();

        // (e2) the per-turn catalog write: open the catalog database, write one
        // row, drop the handle. Mirrors `Session::register_catalog`, which runs
        // every turn against the same path.
        let t = Instant::now();
        {
            const ROW: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("catalog");
            let catalog = home.join("sessions").join("catalog.redb");
            if let Ok(db) = feather_core::database::open(&catalog)
                .or_else(|_| feather_core::database::create(&catalog))
            {
                if let Ok(txn) = db.begin_write() {
                    {
                        if let Ok(mut table) = txn.open_table(ROW) {
                            let _ = table.insert("probe", b"{}".as_slice());
                        }
                    }
                    let _ = txn.commit();
                }
            }
        }
        let d_catalog = t.elapsed();

        // (f) the whole thing
        let t = Instant::now();
        session.commit_turn().unwrap();
        let d_whole = t.elapsed();

        let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
        println!(
            "round {round}: file_ops={:.2} tracked={:.2} precheck={:.2} fs_commit={:.2} msg_snap={:.2} catalog={:.2} | whole={:.2} (writes={} tracked={} precheck={:?})",
            ms(d_fileops),
            ms(d_tracked),
            ms(d_precheck),
            ms(d_fscommit),
            ms(d_snap),
            ms(d_catalog),
            ms(d_whole),
            writes.len(),
            tracked.len(),
            precheck.map(|(a, _)| a.len()),
        );
    }
}

/// Attribute the per-line cost of `AnchorMap::new`.
///
/// `hashline.map.new` says 240 ns per line, which is far more than the 36 ns the
/// hash case reports for the same content. The difference has to live in the
/// four things `new` does that the hash case does not: the anchor draw, the
/// `Vec<String>` ownership transfer, the `HashMap` index build, and the
/// `split_lines` scan. This probe prices each one so the optimisation targets
/// the part that actually costs rather than the part that looks suspicious.
///
/// Run with `feather-bench --probe`.
pub fn hashline_probe() {
    use std::time::Instant;

    const LINES: usize = 1500;
    const ROUNDS: usize = 25;

    let content: String = (0..LINES)
        .map(|i| format!("    let field_{i} = compute_value(input, {i})?; // note {i}\n"))
        .collect();
    let lines: Vec<String> = content.lines().map(str::to_string).collect();

    let median = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    };
    let ns = |d: std::time::Duration, n: usize| d.as_secs_f64() * 1e9 / n as f64;

    // (a) split only
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let v = feather_hashline::engine::split_lines(&content);
        std::hint::black_box(&v);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.split        {:>7.1} ns/line", median(t));

    // (b) split + hash
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let v = feather_hashline::engine::split_lines(&content);
        let h: Vec<u64> = v
            .iter()
            .map(|l| feather_core::message::fnv1a(l.as_bytes()))
            .collect();
        std::hint::black_box(&h);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.split+hash   {:>7.1} ns/line", median(t));

    // (c) split + hash + draw into HashSet
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let v = feather_hashline::engine::split_lines(&content);
        let h: Vec<u64> = v
            .iter()
            .map(|l| feather_core::message::fnv1a(l.as_bytes()))
            .collect();
        let mut rng = feather_hashline::AnchorRng::new(0xC0FFEE);
        let mut used = std::collections::HashSet::with_capacity(LINES * 2);
        let mut anchors = Vec::with_capacity(LINES);
        for _ in 0..v.len() {
            let a = feather_hashline::Anchor::from_index(rng.next_u64());
            if used.insert(a) {
                anchors.push(a);
            }
        }
        std::hint::black_box((&h, &anchors));
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.+draw        {:>7.1} ns/line", median(t));

    // (d) the whole thing, in memory
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let m = feather_hashline::AnchorMap::new(
            std::path::PathBuf::from("probe.rs"),
            content.clone(),
            0xC0FFEE,
        )
        .expect("map builds");
        std::hint::black_box(&m);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.map.new      {:>7.1} ns/line", median(t));

    // (e) serve_rows, isolated from map construction
    let map = feather_hashline::AnchorMap::new(
        std::path::PathBuf::from("probe.rs"),
        content.clone(),
        0xC0FFEE,
    )
    .expect("map builds");
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let rows = map.serve_rows(0, LINES - 1);
        std::hint::black_box(&rows);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.serve.all    {:>7.1} ns/line", median(t));

    // (f) to_str alone: the anchor decode, five divisions per anchor
    let anchors: Vec<feather_hashline::Anchor> =
        (0..LINES).filter_map(|i| map.anchor_at(i)).collect();
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let mut acc = 0usize;
        for a in &anchors {
            acc += a.to_str().len();
        }
        std::hint::black_box(acc);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.anchor.to_str{:>7.1} ns/line", median(t));
    let _ = lines;
}

/// Attribute the per-line cost of the store round trip.
///
/// `hashline.store.warm` reports ~1325 ns per line, five times `AnchorMap::new`
/// in memory. The difference has to be the redb round trip, the `PersistRecord`
/// serialisation and the `index_map` fill. This probe prices each so the
/// optimisation does not go after the hash when the hash is 3% of the number.
pub fn store_probe() {
    use std::time::Instant;

    const LINES: usize = 1500;
    const ROUNDS: usize = 15;

    let dir = std::env::temp_dir().join(format!("feather-probe-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("probe dir");
    let path = dir.join("probe.rs");
    let content: String = (0..LINES)
        .map(|i| format!("    let field_{i} = compute_value(input, {i})?; // note {i}\n"))
        .collect();
    std::fs::write(&path, &content).expect("write sample");

    let median = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    };
    let ns = |d: std::time::Duration, n: usize| d.as_secs_f64() * 1e9 / n as f64;

    let store = feather_hashline::AnchorStore::new(&dir);
    store.invalidate(&path);
    let map = store.build_map(&path).expect("primed map");
    let rec = map.persist_record();

    // (a) serialise the record only
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let bytes = serde_json::to_vec(&rec).expect("serialisable");
        std::hint::black_box(&bytes);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.rec.ser      {:>7.1} ns/line", median(t));

    // (b) one redb put, the same record
    let records = feather_core::records::Records::open(&dir.join("probe.redb")).expect("open");
    let mut t = Vec::new();
    for i in 0..ROUNDS {
        let s = Instant::now();
        records.put(&format!("k{i}"), &rec).expect("put");
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.redb.put     {:>7.1} ns/line", median(t));

    // (c) one redb get
    records.put("probe-key", &rec).expect("seed");
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let got = records
            .get::<feather_hashline::engine::PersistRecord>("probe-key")
            .expect("get")
            .expect("present");
        std::hint::black_box(&got);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.redb.get     {:>7.1} ns/line", median(t));

    // (d) the full warm build, for the total to compare against
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        store.invalidate(&path);
        let s = Instant::now();
        let m = store.build_map(&path).expect("warm build");
        std::hint::black_box(&m);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.store.warm   {:>7.1} ns/line", median(t));

    // (e) the adopt step alone: parse every anchor string back, build the sets.
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let mut m =
            feather_hashline::AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("map");
        let s = Instant::now();
        m.adopt_persist(rec.clone());
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.adopt        {:>7.1} ns/line", median(t));

    // (f) the hash validation pass `build_map` runs before adopting
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let ok = rec
            .hashes
            .iter()
            .zip(content.lines())
            .all(|(h, l)| *h == feather_core::message::fnv1a(l.as_bytes()));
        std::hint::black_box(ok);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.validate     {:>7.1} ns/line", median(t));

    // (g) index_map: one PathBuf clone and one HashMap insert per line.
    let store2 = feather_hashline::AnchorStore::new(&dir.join("idx"));
    let map2 =
        feather_hashline::AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("map");
    let _ = store2.build_map(&path);
    let mut t = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let mut idx: std::collections::HashMap<feather_hashline::Anchor, std::path::PathBuf> =
            std::collections::HashMap::with_capacity(LINES);
        for i in 0..map2.len() {
            if let Some(a) = map2.anchor_at(i) {
                idx.insert(a, path.clone());
            }
        }
        std::hint::black_box(&idx);
        t.push(ns(s.elapsed(), LINES));
    }
    println!("probe.index_map    {:>7.1} ns/line", median(t));

    // (h) why do the one-line edit cases report 11 ms while the 20-line one
    // reports 0.55 ms? Split the edit into map-build, splice and write-back.
    let edir = std::env::temp_dir().join(format!("feather-probe-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&edir);
    std::fs::create_dir_all(&edir).expect("edit dir");
    let epath = edir.join("e.rs");
    let econtent: String = (0..LINES)
        .map(|i| format!("    let field_{i} = compute_value(input, {i})?; // note {i}\n"))
        .collect();
    std::fs::write(&epath, &econtent).expect("write");

    let mut build = Vec::new();
    let mut splice = Vec::new();
    let mut wb = Vec::new();
    let mut after_edit_write = Vec::new();
    for _ in 0..ROUNDS {
        let s = Instant::now();
        let mut m = feather_hashline::AnchorMap::new(epath.clone(), econtent.clone(), 0xC0FFEE)
            .expect("map");
        build.push(s.elapsed().as_secs_f64() * 1e3);

        let a = m.anchor_at(700).expect("anchor");
        let s2 = Instant::now();
        m.replace(a, a, "    let replaced = true;")
            .expect("replace");
        splice.push(s2.elapsed().as_secs_f64() * 1e3);

        // The engine's `replace` ends in write_back, which writes the file. Any
        // filesystem call issued immediately after that write is the one that
        // stalls, so the NEXT iteration's map build would pay it. Prove it: issue
        // a throwaway write here and time the call that follows.
        std::fs::write(&epath, econtent.as_bytes()).expect("write");
        let s4 = Instant::now();
        let _ = std::fs::metadata(&epath).expect("stat");
        after_edit_write.push(s4.elapsed().as_secs_f64() * 1e3);

        // Isolate the raw write of the same content, no engine involved.
        let s3 = Instant::now();
        std::fs::write(&epath, econtent.as_bytes()).expect("write");
        wb.push(s3.elapsed().as_secs_f64() * 1e3);
    }
    println!(
        "probe.edit.build {:.3} ms  replace {:.3} ms  raw write {:.3} ms  stat after write {:.3} ms",
        median(build),
        median(splice),
        median(wb),
        median(after_edit_write)
    );
    let _ = std::fs::remove_dir_all(&edir);

    let _ = std::fs::remove_dir_all(&dir);
}
