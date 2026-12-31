use super::*;

#[test]
fn store_ids_and_inflight_ids_cannot_be_confused() {
    assert!(parse_id("2f-19").is_some());
    assert_eq!(parse_id("+0-+1"), None);
    assert_eq!(parse_id("-0-1"), None);
    assert_eq!(parse_id(&crate::inflight::make_id(1234)), None);
    assert_eq!(parse_id("@1234"), None);
}

/// A `Store` in a temp dir that is removed on drop, panic included.
struct TestStore {
    _dir: tempfile::TempDir,
    store: Store,
}

impl std::ops::Deref for TestStore {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.store
    }
}

fn test_store() -> TestStore {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("history.jsonl"));
    TestStore { _dir: dir, store }
}

#[test]
fn append_list_round_trip() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 10,
            d: "/tmp/one".into(),
            x: 0,
            c: "printf hello".into(),
            m: 1250,
        },
        Entry {
            t: 20,
            d: "/tmp/two".into(),
            x: 1,
            c: "printf 'one\\ntwo'\nprintf done".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();

    let rows = store.list().unwrap();
    assert_eq!(rows.len(), entries.len());
    for (row, entry) in rows.iter().zip(&entries) {
        assert_eq!(&row.entry, entry);
        assert!(!row.id.is_empty() && !row.id.chars().any(|c| c == ' ' || c == '\t' || c == '\n'));
    }
}

#[test]
fn append_adds_missing_newline() {
    let store = test_store();
    let first = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "first".into(),
        m: 0,
    };
    let encoded = serde_json::to_vec(&first).unwrap();
    fs::create_dir_all(store.path.parent().unwrap()).unwrap();
    fs::write(&store.path, &encoded).unwrap();

    let second = Entry {
        t: 20,
        d: "/tmp".into(),
        x: 0,
        c: "second".into(),
        m: 0,
    };
    store.append(&[second]).unwrap();

    let data = fs::read(&store.path).unwrap();
    assert!(
        data.windows(2).any(|w| w[0] == b'}' && w[1] == b'\n'),
        "entries are not separated by a newline: {:?}",
        String::from_utf8_lossy(&data)
    );
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].entry, first);
    assert_eq!(rows[1].entry.c, "second");
}

#[test]
fn rejects_newline_that_would_oversize_trailing_line() {
    let store = test_store();
    let base = serde_json::to_vec(&Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: String::new(),
        m: 0,
    })
    .unwrap();
    let entry = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "x".repeat(MAX_JSON_LINE_SIZE - base.len()),
        m: 0,
    };
    let encoded = serde_json::to_vec(&entry).unwrap();
    assert_eq!(encoded.len(), MAX_JSON_LINE_SIZE);
    fs::create_dir_all(store.path.parent().unwrap()).unwrap();
    fs::write(&store.path, &encoded).unwrap();

    let next = Entry {
        t: 20,
        c: "next".into(),
        d: String::new(),
        x: 0,
        m: 0,
    };
    assert!(store.append(&[next]).is_err());
    let after = fs::read(&store.path).unwrap();
    assert_eq!(after, encoded);
}

#[test]
fn rejects_oversized_entry_without_changing_file() {
    let store = test_store();
    let seed = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "seed".into(),
        m: 0,
    };
    store.append(&[seed]).unwrap();
    let before = fs::read(&store.path).unwrap();

    let oversized = Entry {
        t: 20,
        d: "/tmp".into(),
        x: 0,
        c: "x".repeat(MAX_JSON_LINE_SIZE),
        m: 0,
    };
    assert!(store.append(&[oversized]).is_err());
    let after = fs::read(&store.path).unwrap();
    assert_eq!(after, before);
}

#[test]
fn get_direct_does_not_scan_later_rows() {
    let store = test_store();
    let entry = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "target".into(),
        m: 0,
    };
    store.append(std::slice::from_ref(&entry)).unwrap();
    let rows = store.list().unwrap();

    let mut f = OpenOptions::new().append(true).open(&store.path).unwrap();
    f.write_all(b"not json\n").unwrap();
    drop(f);

    let got = store.get(&rows[0].id).unwrap();
    assert_eq!(got, entry);
}

#[test]
fn get_direct_and_fallback() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 10,
            d: "/tmp".into(),
            x: 0,
            c: "earlier".into(),
            m: 0,
        },
        Entry {
            t: 20,
            d: "/tmp".into(),
            x: 7,
            c: "target\ncontinued".into(),
            m: 0,
        },
        Entry {
            t: 30,
            d: "/tmp".into(),
            x: 0,
            c: "later".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();
    let rows = store.list().unwrap();

    assert_eq!(store.get(&rows[1].id).unwrap(), entries[1]);

    store.delete(&rows[0].id, false).unwrap();
    assert_eq!(store.get(&rows[1].id).unwrap(), entries[1]);
}

#[test]
fn exit_status_distinguishes_ids_and_fallback_get() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 5,
            d: "/tmp".into(),
            x: 0,
            c: "shift offsets".into(),
            m: 0,
        },
        Entry {
            t: 10,
            d: "/tmp".into(),
            x: 0,
            c: "same".into(),
            m: 0,
        },
        Entry {
            t: 10,
            d: "/tmp".into(),
            x: 7,
            c: "same".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();
    let rows = store.list().unwrap();
    assert_ne!(
        rows[1].id, rows[2].id,
        "different exit statuses share an id"
    );

    let ids = [rows[1].id.clone(), rows[2].id.clone()];
    store.delete(&rows[0].id, false).unwrap();
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(store.get(id).unwrap().x, entries[i + 1].x);
    }
}

#[test]
fn duration_distinguishes_ids_and_fallback_get() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 5,
            d: "/tmp".into(),
            x: 0,
            c: "shift offsets".into(),
            m: 0,
        },
        Entry {
            t: 10,
            d: "/tmp".into(),
            x: 0,
            c: "same".into(),
            m: 100,
        },
        Entry {
            t: 10,
            d: "/tmp".into(),
            x: 0,
            c: "same".into(),
            m: 200,
        },
    ];
    store.append(&entries).unwrap();
    let rows = store.list().unwrap();
    assert_ne!(rows[1].id, rows[2].id, "different durations share an id");

    let ids = [rows[1].id.clone(), rows[2].id.clone()];
    store.delete(&rows[0].id, false).unwrap();
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(store.get(id).unwrap().m, entries[i + 1].m);
    }
}

#[test]
fn duplicate_ids_and_delete() {
    let store = test_store();
    let duplicate = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "same".into(),
        m: 0,
    };
    let marker = Entry {
        t: 15,
        d: "/tmp".into(),
        x: 0,
        c: "marker".into(),
        m: 0,
    };
    let other = Entry {
        t: 20,
        d: "/tmp".into(),
        x: 0,
        c: "other".into(),
        m: 0,
    };
    store
        .append(&[
            duplicate.clone(),
            marker.clone(),
            duplicate.clone(),
            other.clone(),
        ])
        .unwrap();
    let rows = store.list().unwrap();
    assert_ne!(rows[0].id, rows[2].id, "duplicate entries share an id");

    store.delete(&rows[0].id, false).unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].entry, marker);
    assert_eq!(rows[1].entry, duplicate);
    assert_eq!(rows[2].entry, other);

    let same_command = vec![
        Entry {
            t: 30,
            d: "/one".into(),
            x: 1,
            c: "same".into(),
            m: 0,
        },
        Entry {
            t: 40,
            d: "/two".into(),
            x: 2,
            c: "same".into(),
            m: 0,
        },
    ];
    store.append(&same_command).unwrap();
    let rows = store.list().unwrap();
    store.delete(&rows[1].id, true).unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].entry, marker);
    assert_eq!(rows[1].entry, other);
}

#[test]
fn delete_falls_back_to_seq_match_even_with_identical_content() {
    let store = test_store();
    let earlier = Entry {
        t: 5,
        c: "earlier".into(),
        d: String::new(),
        x: 0,
        m: 0,
    };
    let duplicate = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "same".into(),
        m: 0,
    };
    let marker = Entry {
        t: 15,
        c: "marker".into(),
        d: String::new(),
        x: 0,
        m: 0,
    };
    store
        .append(&[
            earlier,
            duplicate.clone(),
            marker.clone(),
            duplicate.clone(),
        ])
        .unwrap();
    let rows = store.list().unwrap();
    let stale_id = rows[1].id.clone();
    store.delete(&rows[0].id, false).unwrap();

    store.delete(&stale_id, false).unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].entry, marker);
    assert_eq!(rows[1].entry, duplicate);
}

#[test]
fn delete_nonexistent_id() {
    let store = test_store();
    let entry = Entry {
        t: 10,
        d: "/tmp".into(),
        x: 0,
        c: "keep".into(),
        m: 0,
    };
    store.append(&[entry]).unwrap();
    let before = fs::read(&store.path).unwrap();

    store.delete("0-0", false).unwrap();
    assert_eq!(fs::read(&store.path).unwrap(), before);
}

#[test]
fn append_tightens_loose_permissions_but_keeps_owner_bits() {
    let store = test_store();
    fs::create_dir_all(store.path.parent().unwrap()).unwrap();
    fs::write(&store.path, b"").unwrap();
    fs::set_permissions(&store.path, fs::Permissions::from_mode(0o644)).unwrap();

    store
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "secret --token=x".into(),
            m: 0,
        }])
        .unwrap();
    let mode = fs::metadata(&store.path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "append left group/other able to read history");

    fs::set_permissions(&store.path, fs::Permissions::from_mode(0o744)).unwrap();
    store
        .append(&[Entry {
            t: 2,
            d: String::new(),
            x: 0,
            c: "next".into(),
            m: 0,
        }])
        .unwrap();
    let mode = fs::metadata(&store.path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o700,
        "append did not clear group/other, or clobbered owner bits"
    );
}

#[test]
fn ids_are_offset_and_sequence_number() {
    let store = test_store();
    store
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "echo hi".into(),
            m: 0,
        }])
        .unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows[0].id, "0-1");
}

#[test]
fn sequence_persists_across_separate_store_instances() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");

    Store::new(path.clone())
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "first".into(),
            m: 0,
        }])
        .unwrap();
    Store::new(path.clone())
        .append(&[Entry {
            t: 2,
            d: String::new(),
            x: 0,
            c: "second".into(),
            m: 0,
        }])
        .unwrap();

    let rows = Store::new(path).list().unwrap();
    assert_eq!(rows[0].id, "0-1");
    assert_ne!(
        rows[0].id, rows[1].id,
        "separate processes reused a sequence number"
    );
}

#[test]
fn seq_recovers_from_last_line_when_sidecar_lost() {
    let store = test_store();
    store
        .append(&[
            Entry {
                t: 1,
                d: String::new(),
                x: 0,
                c: "one".into(),
                m: 0,
            },
            Entry {
                t: 2,
                d: String::new(),
                x: 0,
                c: "two".into(),
                m: 0,
            },
            Entry {
                t: 3,
                d: String::new(),
                x: 0,
                c: "three".into(),
                m: 0,
            },
        ])
        .unwrap();
    let seq_path = PathBuf::from(format!("{}.seq", store.path.display()));
    assert_eq!(fs::read_to_string(&seq_path).unwrap(), "3");
    fs::remove_file(&seq_path).unwrap();

    store
        .append(&[Entry {
            t: 4,
            d: String::new(),
            x: 0,
            c: "four".into(),
            m: 0,
        }])
        .unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(
        rows[3].id.ends_with("-4"),
        "recovered sequence collided with an existing id: {}",
        rows[3].id
    );
    assert_eq!(fs::read_to_string(&seq_path).unwrap(), "4");
}

#[test]
fn seq_recovers_from_last_line_when_sidecar_corrupt() {
    let store = test_store();
    store
        .append(&[
            Entry {
                t: 1,
                d: String::new(),
                x: 0,
                c: "one".into(),
                m: 0,
            },
            Entry {
                t: 2,
                d: String::new(),
                x: 0,
                c: "two".into(),
                m: 0,
            },
        ])
        .unwrap();
    let seq_path = PathBuf::from(format!("{}.seq", store.path.display()));
    fs::write(&seq_path, "not a number").unwrap();

    store
        .append(&[Entry {
            t: 3,
            d: String::new(),
            x: 0,
            c: "three".into(),
            m: 0,
        }])
        .unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows[2].id.ends_with("-3"),
        "recovered sequence collided with an existing id: {}",
        rows[2].id
    );
}

#[test]
fn negative_seq_triggers_recovery_instead_of_being_trusted() {
    let store = test_store();
    store
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "one".into(),
            m: 0,
        }])
        .unwrap();
    let seq_path = PathBuf::from(format!("{}.seq", store.path.display()));
    fs::write(&seq_path, "-5").unwrap();

    store
        .append(&[Entry {
            t: 2,
            d: String::new(),
            x: 0,
            c: "two".into(),
            m: 0,
        }])
        .unwrap();
    let rows = store.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(
        rows[0].id, rows[1].id,
        "negative sidecar was trusted and reused an id"
    );
}

#[test]
fn negative_recovered_seq_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    fs::write(
        &path,
        format!("{}\n", r#"{"i":-1,"t":1,"d":"","x":0,"c":"bad"}"#),
    )
    .unwrap();

    let store = Store::new(path);
    let err = store.append(&[Entry {
        t: 2,
        d: String::new(),
        x: 0,
        c: "two".into(),
        m: 0,
    }]);
    assert!(
        err.is_err(),
        "a negative recovered sequence number must not be trusted"
    );
}

#[test]
fn seq_overflow_is_rejected_without_touching_file() {
    let store = test_store();
    store
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "one".into(),
            m: 0,
        }])
        .unwrap();
    let before = fs::read(&store.path).unwrap();
    fs::write(store.seq_path(), u64::MAX.to_string()).unwrap();

    assert!(store
        .append(&[Entry {
            t: 2,
            d: String::new(),
            x: 0,
            c: "two".into(),
            m: 0,
        }])
        .is_err());
    assert_eq!(fs::read(&store.path).unwrap(), before);
}

#[test]
fn seq_above_i64_max_round_trips_across_all_operations() {
    let store = test_store();
    fs::create_dir_all(store.path.parent().unwrap()).unwrap();
    let base = i64::MAX as u64;
    fs::write(store.seq_path(), base.to_string()).unwrap();

    store
        .append(&[Entry {
            t: 1,
            d: "/tmp".into(),
            x: 0,
            c: "high seq".into(),
            m: 0,
        }])
        .unwrap();

    let rows = store.query(&Query::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].entry.c, "high seq");
    assert_eq!(store.get(&rows[0].id).unwrap().c, "high seq");

    // Removing .seq forces recovery from the JSONL line with i > i64::MAX.
    fs::remove_file(store.seq_path()).unwrap();
    store
        .append(&[Entry {
            t: 2,
            d: "/tmp".into(),
            x: 0,
            c: "next high seq".into(),
            m: 0,
        }])
        .unwrap();
    let rows = store.query(&Query::default()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].entry.c, "next high seq");

    store.delete(&rows[0].id, false).unwrap();
    assert_eq!(store.query(&Query::default()).unwrap().len(), 1);
}

#[test]
fn write_seq_replaces_stale_temp_symlink_without_following_it() {
    let store = test_store();
    let victim = store.path.parent().unwrap().join("victim");
    fs::create_dir_all(store.path.parent().unwrap()).unwrap();
    fs::write(&victim, b"untouched").unwrap();
    let seq_tmp = PathBuf::from(format!("{}.tmp", store.seq_path().display()));
    std::os::unix::fs::symlink(&victim, &seq_tmp).unwrap();

    store
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "safe".into(),
            m: 0,
        }])
        .unwrap();

    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(fs::read_to_string(store.seq_path()).unwrap(), "1");
}

#[test]
fn nth_line_start_from_end_cases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    let at = |content: &[u8], n: usize| -> (u64, bool) {
        fs::write(&path, content).unwrap();
        let mut f = File::open(&path).unwrap();
        nth_line_start_from_end(&mut f, content.len() as u64, n).unwrap()
    };

    assert_eq!(at(b"", 1), (0, true));
    assert_eq!(at(b"abc", 0), (0, true));
    assert_eq!(at(b"ab\ncd\n", 1), (3, false));
    assert_eq!(at(b"ab\ncd\n", 2), (0, true));
    assert_eq!(at(b"ab\ncd\n", 9), (0, true));
    assert_eq!(at(b"ab\ncd", 1), (3, false));
    assert_eq!(at(b"a\nb\nc\nd\n", 3), (2, false));

    let mut content = String::new();
    for i in 0..20_000 {
        use std::fmt::Write;
        writeln!(content, "line{i}").unwrap();
    }
    let (off, hit) = at(content.as_bytes(), 1);
    assert!(!hit);
    let off = usize::try_from(off).unwrap();
    assert_eq!(&content[off..], "line19999\n");
    let (off, hit) = at(content.as_bytes(), 15_000);
    assert!(!hit);
    let off = usize::try_from(off).unwrap();
    assert_eq!(content[off..].lines().next().unwrap(), "line5000");
    assert_eq!(content[off..].lines().count(), 15_000);
}

#[test]
fn limit_matches_the_unlimited_query_and_yields_usable_ids() {
    let store = test_store();
    let dirs = ["/a", "/b", "/a", "/c"];
    let entries: Vec<Entry> = (0..500_i64)
        .map(|n| Entry {
            t: 1_700_000_000 + n,
            d: dirs[usize::try_from(n).unwrap() % dirs.len()].into(),
            x: 0,
            c: format!("command number {n} {}", "x".repeat(200)),
            m: 0,
        })
        .collect();
    store.append(&entries).unwrap();

    let all = store.query(&Query::default()).unwrap();
    assert_eq!(all.len(), 500);
    assert_eq!(all[0].entry.t, 1_700_000_000 + 499);

    for want in [1usize, 2, 7, 128, 499, 500, 501, 5000] {
        let got = store
            .query(&Query {
                dir: None,
                limit: Some(want),
                uniq: false,
            })
            .unwrap();
        assert_eq!(got.len(), want.min(500), "limit {want}");
        for (g, a) in got.iter().zip(all.iter()) {
            assert_eq!(g.id, a.id, "limit {want}");
            assert_eq!(g.entry, a.entry, "limit {want}");
        }
    }

    let tail = store
        .query(&Query {
            dir: None,
            limit: Some(3),
            uniq: false,
        })
        .unwrap();
    for row in &tail {
        assert_eq!(store.get(&row.id).unwrap(), row.entry, "id {}", row.id);
    }
}

#[test]
fn limit_with_sparse_dir_filter_widens_the_window() {
    let store = test_store();
    let entries: Vec<Entry> = (0..1000_i64)
        .map(|n| Entry {
            t: 1_700_000_000 + n,
            d: if n % 50 == 0 {
                "/rare".into()
            } else {
                "/common".into()
            },
            x: 0,
            c: format!("cmd {n}"),
            m: 0,
        })
        .collect();
    store.append(&entries).unwrap();

    let all = store
        .query(&Query {
            dir: Some("/rare".into()),
            limit: None,
            uniq: false,
        })
        .unwrap();
    assert_eq!(all.len(), 20);
    for want in [1usize, 5, 20, 21] {
        let got = store
            .query(&Query {
                dir: Some("/rare".into()),
                limit: Some(want),
                uniq: false,
            })
            .unwrap();
        assert_eq!(got.len(), want.min(20), "sparse limit {want}");
        for (g, a) in got.iter().zip(all.iter()) {
            assert_eq!(g.id, a.id);
            assert_eq!(g.entry.d, "/rare");
        }
    }
}

#[test]
fn limit_on_missing_or_empty_store() {
    let store = test_store();
    let q = Query {
        dir: None,
        limit: Some(10),
        uniq: false,
    };
    assert!(store.query(&q).unwrap().is_empty());

    fs::create_dir_all(store.path.parent().unwrap()).unwrap();
    fs::write(&store.path, b"").unwrap();
    assert!(store.query(&q).unwrap().is_empty());

    store
        .append(&[Entry {
            t: 1,
            d: String::new(),
            x: 0,
            c: "only".into(),
            m: 0,
        }])
        .unwrap();
    assert_eq!(store.query(&q).unwrap().len(), 1);
    assert!(store
        .query(&Query {
            dir: None,
            limit: Some(0),
            uniq: false,
        })
        .unwrap()
        .is_empty());
}

#[test]
fn limit_reads_a_file_whose_last_line_lacks_a_newline() {
    let store = test_store();
    store
        .append(&[
            Entry {
                t: 1,
                d: "/x".into(),
                x: 0,
                c: "first".into(),
                m: 0,
            },
            Entry {
                t: 2,
                d: "/x".into(),
                x: 0,
                c: "second".into(),
                m: 0,
            },
        ])
        .unwrap();
    let mut data = fs::read(&store.path).unwrap();
    assert_eq!(data.pop(), Some(b'\n'));
    fs::write(&store.path, &data).unwrap();

    let got = store
        .query(&Query {
            dir: None,
            limit: Some(1),
            uniq: false,
        })
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].entry.c, "second");
}

#[test]
fn uniq_collapses_consecutive_repeats_to_newest() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 1,
            d: "/a".into(),
            x: 0,
            c: "one".into(),
            m: 0,
        },
        Entry {
            t: 2,
            d: "/a".into(),
            x: 0,
            c: "same".into(),
            m: 10,
        },
        Entry {
            t: 3,
            d: "/a".into(),
            x: 1,
            c: "same".into(),
            m: 20,
        },
        Entry {
            t: 4,
            d: "/a".into(),
            x: 0,
            c: "same".into(),
            m: 30,
        },
        Entry {
            t: 5,
            d: "/a".into(),
            x: 0,
            c: "two".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();

    let rows = store
        .query(&Query {
            dir: None,
            limit: None,
            uniq: true,
        })
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].entry.c, "two");
    assert_eq!(rows[0].count, 1);
    assert_eq!(rows[1].entry.c, "same");
    assert_eq!(rows[1].entry.t, 4);
    assert_eq!(rows[1].count, 3);
    assert_eq!(rows[2].entry.c, "one");
    assert_eq!(rows[2].count, 1);
}

#[test]
fn uniq_keeps_duplicates_separated_by_other_commands() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 1,
            d: "/a".into(),
            x: 0,
            c: "same".into(),
            m: 0,
        },
        Entry {
            t: 2,
            d: "/a".into(),
            x: 0,
            c: "other".into(),
            m: 0,
        },
        Entry {
            t: 3,
            d: "/a".into(),
            x: 0,
            c: "same".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();

    let rows = store
        .query(&Query {
            dir: None,
            limit: None,
            uniq: true,
        })
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].entry.c, "same");
    assert_eq!(rows[1].entry.c, "other");
    assert_eq!(rows[2].entry.c, "same");
}

#[test]
fn uniq_with_limit_reads_past_boundary_run_for_exact_count() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 1,
            d: "/a".into(),
            x: 0,
            c: "D".into(),
            m: 0,
        },
        Entry {
            t: 2,
            d: "/a".into(),
            x: 0,
            c: "D".into(),
            m: 0,
        },
        Entry {
            t: 3,
            d: "/a".into(),
            x: 0,
            c: "D".into(),
            m: 0,
        },
        Entry {
            t: 4,
            d: "/a".into(),
            x: 0,
            c: "E".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();

    let rows = store
        .query(&Query {
            dir: None,
            limit: Some(2),
            uniq: true,
        })
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].entry.c, "E");
    assert_eq!(rows[0].count, 1);
    assert_eq!(rows[1].entry.c, "D");
    assert_eq!(rows[1].entry.t, 3);
    assert_eq!(rows[1].count, 3, "boundary run count was truncated");
}

#[test]
fn uniq_with_limit_reads_back_until_it_has_limit_rows() {
    let store = test_store();
    let entries: Vec<Entry> = (0..10_i64)
        .map(|n| Entry {
            t: 1_700_000_000 + n,
            d: "/a".into(),
            x: 0,
            c: if n >= 5 {
                "repeat".into()
            } else {
                format!("cmd{n}")
            },
            m: 0,
        })
        .collect();
    store.append(&entries).unwrap();

    let rows = store
        .query(&Query {
            dir: None,
            limit: Some(5),
            uniq: true,
        })
        .unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0].entry.c, "repeat");
    assert_eq!(rows[0].entry.t, 1_700_000_000 + 9);
    assert_eq!(rows[1].entry.c, "cmd4");
    assert_eq!(rows[4].entry.c, "cmd1");
}

#[test]
fn uniq_with_limit_returns_what_exists_when_shorter() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 1,
            d: "/a".into(),
            x: 0,
            c: "one".into(),
            m: 0,
        },
        Entry {
            t: 2,
            d: "/a".into(),
            x: 0,
            c: "one".into(),
            m: 0,
        },
        Entry {
            t: 3,
            d: "/a".into(),
            x: 0,
            c: "two".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();

    let rows = store
        .query(&Query {
            dir: None,
            limit: Some(10),
            uniq: true,
        })
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].entry.c, "two");
    assert_eq!(rows[1].entry.c, "one");
    assert_eq!(rows[1].count, 2);
}

#[test]
fn uniq_applies_within_the_dir_filter() {
    let store = test_store();
    let entries = vec![
        Entry {
            t: 1,
            d: "/a".into(),
            x: 0,
            c: "same".into(),
            m: 0,
        },
        Entry {
            t: 2,
            d: "/b".into(),
            x: 0,
            c: "same".into(),
            m: 0,
        },
        Entry {
            t: 3,
            d: "/a".into(),
            x: 0,
            c: "same".into(),
            m: 0,
        },
    ];
    store.append(&entries).unwrap();

    let rows = store
        .query(&Query {
            dir: Some("/a".into()),
            limit: None,
            uniq: true,
        })
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].entry.t, 3);
    assert_eq!(rows[0].count, 2);
}

#[test]
fn read_last_line_cases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");

    let read = |content: &[u8]| -> Option<Vec<u8>> {
        fs::write(&path, content).unwrap();
        let mut f = File::open(&path).unwrap();
        read_last_line(&mut f, content.len() as u64).unwrap()
    };

    assert_eq!(read(b""), None);
    assert_eq!(read(b"abc"), Some(b"abc".to_vec()));
    assert_eq!(read(b"abc\n"), Some(b"abc".to_vec()));
    assert_eq!(read(b"ab\ncd\n"), Some(b"cd".to_vec()));
    assert_eq!(read(b"ab\ncd"), Some(b"cd".to_vec()));
    assert_eq!(read(b"\n"), Some(b"".to_vec()));

    let long_line = "x".repeat(100_000);
    let content = format!("first\n{long_line}\n");
    assert_eq!(read(content.as_bytes()), Some(long_line.into_bytes()));

    let long_line = "y".repeat(100_000);
    let content = format!("first\n{long_line}");
    assert_eq!(read(content.as_bytes()), Some(long_line.into_bytes()));
}
