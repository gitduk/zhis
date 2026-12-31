//! End-to-end tests against the real binary: exit-code conventions, stdin
//! handling, CLI parsing, and the row-layout contract `zhis init` hands to zsh.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn hist(dir: &Path) -> PathBuf {
    dir.join("history.jsonl")
}

/// The binary with an isolated store. `HOME` is redirected too, so a bug in
/// `data_path`'s precedence cannot reach the developer's real history.
fn zhis(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_zhis"));
    c.env("ZHIS_FILE", hist(dir)).env("HOME", dir);
    c
}

fn run(dir: &Path, args: &[&str]) -> Output {
    zhis(dir).args(args).output().unwrap()
}

fn add(dir: &Path, cmd: &str, args: &[&str]) -> Output {
    let mut child = zhis(dir)
        .arg("add")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(cmd.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn no_args_and_unknown_command_are_usage_errors() {
    let dir = tempfile::tempdir().unwrap();

    let out = run(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Usage:"));

    let out = run(dir.path(), &["frobnicate"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unrecognized subcommand"));
}

#[test]
fn help_and_version_go_to_stdout_and_succeed() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["help"][..],
        &["-h"],
        &["--help"],
        &["list", "-h"],
        &["add", "--help"],
    ] {
        let out = run(dir.path(), args);
        assert!(out.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("Usage:"),
            "{args:?}"
        );
    }
    let out = run(dir.path(), &["--version"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("zhis "));
}

#[test]
fn help_documents_environment_variables() {
    let dir = tempfile::tempdir().unwrap();
    let out = stdout(&run(dir.path(), &["--help"]));
    for var in ["ZHIS_FILE", "ZHIS_LIST_LIMIT", "XDG_STATE_HOME"] {
        assert!(out.contains(var), "missing {var} in --help");
    }
}

#[test]
fn undefined_flag_extra_positional_and_missing_id_are_usage_errors() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["list", "--bogus", "x"][..],
        &["list", "unexpected"],
        &["init", "bash"],
        &["get"],
        &["fit"],
        &["delete"],
    ] {
        let out = run(dir.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    assert!(!hist(dir.path()).exists());
}

#[test]
fn hyphen_values_work_consistently_on_add_list_and_id_flags() {
    let dir = tempfile::tempdir().unwrap();
    let out = add(
        dir.path(),
        "echo ok\n",
        &["--dir", "-foo", "--pid", "-1", "--ms", "-5", "--ts", "-100"],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ignoring --pid"),
        "expected --pid warning: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scoped = stdout(&run(dir.path(), &["list", "--dir", "-foo"]));
    assert!(scoped.contains("echo ok"), "got: {scoped:?}");
}

#[test]
fn add_reads_stdin_then_list_and_get_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    assert!(add(
        dir.path(),
        "echo one\n",
        &["--dir", "/tmp/a", "--exit", "0", "--ms", "1250"]
    )
    .status
    .success());
    assert!(add(
        dir.path(),
        "printf a\nprintf b",
        &["--dir", "/tmp/b", "--exit", "1"]
    )
    .status
    .success());

    let rows = stdout(&run(dir.path(), &["list"]));
    let lines: Vec<&str> = rows.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("printf a"), "{:?}", lines[0]);
    assert!(
        !lines[0].contains("printf b"),
        "multiline leaked a second row"
    );
    assert!(
        lines[0].contains('⏎'),
        "no multiline marker: {:?}",
        lines[0]
    );
    assert!(
        lines[1].contains("echo one") && lines[1].contains("1.2s"),
        "{:?}",
        lines[1]
    );

    let scoped = stdout(&run(dir.path(), &["list", "--dir", "/tmp/a"]));
    assert_eq!(scoped.lines().count(), 1);
    assert!(scoped.contains("echo one"));

    let id = first_field(dir.path(), lines[0]);
    let got = stdout(&run(dir.path(), &["get", "--id", &id]));
    assert_eq!(got, "printf a\nprintf b\n");
}

#[test]
fn add_ignores_blank_command_without_creating_a_store() {
    let dir = tempfile::tempdir().unwrap();
    assert!(add(dir.path(), "   \n", &["--dir", "/tmp", "--exit", "0"])
        .status
        .success());
    assert!(!hist(dir.path()).exists());
    assert_eq!(stdout(&run(dir.path(), &["list"])), "");
}

#[test]
fn get_with_unknown_signed_or_huge_offset_id_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    add(dir.path(), "present", &["--dir", "/tmp", "--exit", "0"]);
    for id in [
        "zzz-zzz",
        "not-an-id-at-all",
        "+0-+1",
        "-1",
        "-0-1",
        "1y2p0ij32e8e8-rr",
    ] {
        let out = run(dir.path(), &["get", "--id", id]);
        assert_eq!(out.status.code(), Some(1), "get --id {id}");
        assert!(out.stdout.is_empty());
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr for {id}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn delete_all_removes_every_row_with_that_command() {
    let dir = tempfile::tempdir().unwrap();
    for (i, cmd) in ["dup", "keep", "dup"].iter().enumerate() {
        add(
            dir.path(),
            cmd,
            &[
                "--dir",
                "/tmp",
                "--exit",
                "0",
                "--ts",
                &(100 + i).to_string(),
            ],
        );
    }
    let rows = stdout(&run(dir.path(), &["list"]));
    let dup_line = rows.lines().find(|l| l.contains("dup")).unwrap();
    let id = first_field(dir.path(), dup_line);

    assert!(run(dir.path(), &["delete", "--id", &id, "--all"])
        .status
        .success());
    let rows = stdout(&run(dir.path(), &["list"]));
    assert_eq!(rows.lines().count(), 1);
    assert!(rows.contains("keep"));

    assert!(run(dir.path(), &["delete", "--id", &id]).status.success());
}

#[test]
fn list_limit_returns_the_newest_rows_and_zero_means_unlimited() {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..20 {
        add(
            dir.path(),
            &format!("cmd{n:02}"),
            &[
                "--dir",
                "/tmp",
                "--exit",
                "0",
                "--ts",
                &(1_700_000_000 + n).to_string(),
            ],
        );
    }

    let full = stdout(&run(dir.path(), &["list"]));
    assert_eq!(full.lines().count(), 20);

    let limited = stdout(&run(dir.path(), &["list", "--limit", "3"]));
    assert_eq!(limited.lines().count(), 3);
    assert_eq!(
        limited.lines().collect::<Vec<_>>(),
        full.lines().take(3).collect::<Vec<_>>()
    );
    assert!(limited.contains("cmd19") && !limited.contains("cmd16"));

    let unlimited = stdout(&run(dir.path(), &["list", "-n", "0"]));
    assert_eq!(unlimited.lines().count(), 20);

    assert_eq!(
        stdout(&run(dir.path(), &["list", "--limit", "999"]))
            .lines()
            .count(),
        20
    );

    assert_eq!(
        run(dir.path(), &["list", "--limit", "-1"]).status.code(),
        Some(2)
    );
    assert_eq!(
        run(dir.path(), &["list", "--limit", "abc"]).status.code(),
        Some(2)
    );
}

#[test]
fn list_uniq_collapses_consecutive_repeats_to_newest() {
    let dir = tempfile::tempdir().unwrap();
    for (cmd, n) in [
        ("dup", 1),
        ("dup", 2),
        ("dup", 3),
        ("keep", 4),
        ("dup", 5),
        ("dup", 6),
    ] {
        add(
            dir.path(),
            cmd,
            &[
                "--dir",
                "/tmp",
                "--exit",
                "0",
                "--ts",
                &(1_700_000_000 + n).to_string(),
            ],
        );
    }

    assert_eq!(stdout(&run(dir.path(), &["list"])).lines().count(), 6);

    let uniq = stdout(&run(dir.path(), &["list", "--uniq"]));
    let lines: Vec<&str> = uniq.lines().collect();
    assert_eq!(lines.len(), 3, "got: {lines:?}");
    assert!(lines[0].contains("dup") && lines[0].contains("×2"));
    assert!(lines[1].contains("keep"));
    assert!(lines[2].contains("dup") && lines[2].contains("×3"));
}

#[test]
fn list_uniq_with_limit_keeps_boundary_run_count() {
    let dir = tempfile::tempdir().unwrap();
    for (cmd, n) in [("D", 1), ("D", 2), ("D", 3), ("E", 4)] {
        add(
            dir.path(),
            cmd,
            &[
                "--dir",
                "/tmp",
                "--exit",
                "0",
                "--ts",
                &(1_700_000_000 + n).to_string(),
            ],
        );
    }

    let out = stdout(&run(dir.path(), &["list", "--limit", "2", "--uniq"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "got: {lines:?}");
    assert!(lines[0].contains('E'));
    assert!(
        lines[1].contains('D') && lines[1].contains("×3"),
        "got: {:?}",
        lines[1]
    );
}

#[test]
fn list_uniq_with_limit_returns_limit_distinct_commands() {
    let dir = tempfile::tempdir().unwrap();
    for (cmd, n) in [
        ("cmd0", 0),
        ("cmd1", 1),
        ("cmd2", 2),
        ("cmd3", 3),
        ("dup", 4),
        ("dup", 5),
        ("dup", 6),
    ] {
        add(
            dir.path(),
            cmd,
            &[
                "--dir",
                "/tmp",
                "--exit",
                "0",
                "--ts",
                &(1_700_000_000 + n).to_string(),
            ],
        );
    }

    let out = stdout(&run(dir.path(), &["list", "--limit", "3", "--uniq"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "got: {lines:?}");
    assert!(lines[0].contains("dup"));
    assert!(lines[1].contains("cmd3"));
    assert!(lines[2].contains("cmd2"));
}

#[test]
fn init_layout_vars_match_what_list_actually_emits() {
    let dir = tempfile::tempdir().unwrap();
    add(dir.path(), "cargo build", &["--dir", "/tmp", "--exit", "0"]);

    let script = stdout(&run(dir.path(), &["init"]));
    let explicit = stdout(&run(dir.path(), &["init", "zsh"]));
    assert_eq!(script, explicit);

    let delim = parse_delim(&script);
    let id_field: usize = var(&script, "_zhis_id_field").parse().unwrap();
    assert_eq!(var(&script, "_zhis_with_nth"), "'2..'");

    let row = stdout(&run(dir.path(), &["list"]));
    let row = row.lines().next().unwrap();
    let fields: Vec<&str> = row.split(delim).collect();
    assert!(fields.len() >= 2, "row has no {delim:?} separator: {row:?}");

    let id = fields[id_field - 1];
    let got = run(dir.path(), &["get", "--id", id]);
    assert!(got.status.success(), "id from field {id_field} rejected");
    assert_eq!(stdout(&got), "cargo build\n");
    assert!(
        !id.contains(' ') && id.contains('-'),
        "unexpected id: {id:?}"
    );
}

#[test]
fn init_arrow_binds_are_opt_out() {
    let dir = tempfile::tempdir().unwrap();

    let with = stdout(&run(dir.path(), &["init"]));
    assert!(with.contains("'^[[A'"));
    assert!(with.contains("'^R'"));

    let without = stdout(&run(dir.path(), &["init", "--no-arrow-binds"]));
    assert!(!without.contains("'^[[A'"));
    assert!(without.contains("'^R'"));
}

#[test]
fn init_defaults_the_dedupe_toggle_on_and_passes_paths_via_env() {
    let dir = tempfile::tempdir().unwrap();
    let out = stdout(&run(dir.path(), &["init"]));
    assert!(out.contains("print -r -- on > \"$ufile\""));
    assert!(out.contains("_ZHIS_PWD=\"$PWD\""));
    assert!(out.contains("} always {"));
}

#[test]
fn zsh_integration_resists_fzf_bind_injection_and_handles_hooks() {
    let has = |cmd: &str| {
        Command::new(cmd)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if !has("zsh") || !has("fzf") {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let nasty = dir
        .path()
        .join("a 'b' $x )+reload(echo INJECTED)+execute-silent(true");
    std::fs::create_dir_all(&nasty).unwrap();
    let tmpdir = dir
        .path()
        .join("tmp)+reload(echo INJECTED)+execute-silent(true");
    std::fs::create_dir_all(&tmpdir).unwrap();
    let xdg = dir
        .path()
        .join("xdg)+reload(echo INJECTED)+execute-silent(true");
    std::fs::create_dir_all(&xdg).unwrap();

    let bin_dir = Path::new(env!("CARGO_BIN_EXE_zhis")).parent().unwrap();
    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let script = r#"
        eval "$(zhis init)"
        _zhis_preexec "echo safe_cmd"
        _zhis_precmd
        _zhis_preexec " echo secret"
        _zhis_precmd
        HIST_EXCLUDE=(ls)
        _zhis_preexec $'ls\t-la'
        _zhis_precmd
        # Run the picker non-interactively via an fzf wrapper injecting --filter.
        fzf() {
            command fzf --filter="" "$@"
        }
        out=$(ZHIS_LIST_LIMIT=99999999999999999999999999 _fhistory_select "")
        print -r -- "OUT=$out"
        print -r -- "LIST=$(zhis list)"
    "#;
    let out = Command::new("zsh")
        .args(["-fc", script])
        .current_dir(&nasty)
        .env("PATH", path_env)
        .env("HOME", dir.path())
        .env("TMPDIR", &tmpdir)
        .env("XDG_STATE_HOME", &xdg)
        .env("ZHIS_FILE", hist(dir.path()))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout_s = stdout(&out);
    let stderr_s = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stdout_s.contains("INJECTED"),
        "bind injection: {stdout_s:?}"
    );
    assert!(
        stderr_s.contains("ignoring out-of-range ZHIS_LIST_LIMIT"),
        "missing overflow warning: {stderr_s:?}"
    );
    assert!(
        stdout_s.contains("echo safe_cmd"),
        "missing cmd: {stdout_s:?}"
    );
    assert!(
        !stdout_s.contains("secret"),
        "leading space leaked: {stdout_s:?}"
    );
    assert!(
        !stdout_s.contains("ls\t-la"),
        "HIST_EXCLUDE tab leaked: {stdout_s:?}"
    );
    // Confirm temp files were cleaned up inside $TMPDIR.
    assert_eq!(std::fs::read_dir(&tmpdir).unwrap().count(), 0);
}

#[test]
fn ctrl_r_is_bound_in_every_keymap_the_user_types_in() {
    let dir = tempfile::tempdir().unwrap();
    let out = stdout(&run(dir.path(), &["init"]));
    for km in ["emacs", "viins", "vicmd"] {
        assert!(
            out.contains(&format!("bindkey -M {km} '^R'")),
            "unbound in {km}"
        );
    }
}

#[test]
fn init_pins_the_preview_geometry_its_height_math_assumes() {
    let dir = tempfile::tempdir().unwrap();
    let out = stdout(&run(dir.path(), &["init"]));
    assert!(out.contains("--preview-border=rounded"));
    assert!(out.contains("--preview-wrap-sign=\"\""));
    assert!(out.contains("--tabstop=1"));
}

#[test]
fn fit_bounds_the_folded_row_by_its_real_count() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(99);
    for _ in 0..2 {
        add(dir.path(), &long, &["--dir", "/tmp", "--exit", "0"]);
    }
    let uniq = stdout(&run(dir.path(), &["list", "--uniq"]));
    let id = first_field(dir.path(), uniq.lines().next().unwrap());
    let fit = |count: &str| {
        run(
            dir.path(),
            &["fit", "--id", &id, "--cols", "115", "--count", count],
        )
    };

    assert!(!fit("").status.success());
    assert_eq!(stdout(&fit("×2")).trim(), "1");
}

#[test]
fn fit_and_list_handle_ansi_escapes_and_multibyte_after_esc() {
    let dir = tempfile::tempdir().unwrap();
    add(
        dir.path(),
        "echo \x1b中foo",
        &["--dir", "/tmp", "--exit", "0"],
    );
    add(
        dir.path(),
        "ls\x1b[31mbar",
        &["--dir", "/tmp", "--exit", "0"],
    );
    let rows = stdout(&run(dir.path(), &["list"]));
    let lines: Vec<&str> = rows.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].contains("lsbar") && !lines[0].contains("[31m"),
        "{:?}",
        lines[0]
    );

    let id = first_field(dir.path(), lines[1]);
    let fit = run(dir.path(), &["fit", "--id", &id, "--cols", "80"]);
    assert_eq!(
        fit.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&fit.stderr)
    );
}

#[test]
fn fit_sizes_the_preview_from_the_row_the_picker_will_draw() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(113);
    add(dir.path(), &long, &["--dir", "/tmp", "--exit", "0"]);
    let row = stdout(&run(dir.path(), &["list"]));
    let id = first_field(dir.path(), row.lines().next().unwrap());
    let fit = |cols: &str| run(dir.path(), &["fit", "--id", &id, "--cols", cols]);

    assert_eq!(stdout(&fit("115")).trim(), "2");
    assert!(!fit("200").status.success());
    assert_eq!(stdout(&fit("")).trim(), "2");
    let gone = run(dir.path(), &["fit", "--id", "0-999", "--cols", "115"]);
    assert_eq!(gone.status.code(), Some(1));
}

#[test]
fn import_decodes_metafied_history_and_accepts_double_dash() {
    let dir = tempfile::tempdir().unwrap();
    let weird = dir.path().join("-zsh_history");
    std::fs::write(
        &weird,
        b": 1700000000:0;echo \xe4\xb8\xad\xe6\x83\xb6\x83\xa7\n",
    )
    .unwrap();

    let out = run(dir.path(), &["import", "--", weird.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = stdout(&run(dir.path(), &["list"]));
    assert!(rows.contains("echo 中文"), "got: {rows:?}");
}

#[test]
fn import_jsonl_reads_stdin_and_reports_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = zhis(dir.path())
        .arg("import-jsonl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ndjson = concat!(
        r#"{"t":10,"d":"/tmp","x":0,"c":"one","m":5}"#,
        "\n\n",
        r#"{"t":20,"d":"/tmp","x":1,"c":"two"}"#,
        "\n",
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(ndjson.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(stdout(&out), "imported 2 entries\n");
    assert_eq!(stdout(&run(dir.path(), &["list"])).lines().count(), 2);
}

fn first_field(dir: &Path, row: &str) -> String {
    let script = stdout(&run(dir, &["init"]));
    let delim = parse_delim(&script);
    let idx: usize = var(&script, "_zhis_id_field").parse().unwrap();
    row.split(delim).nth(idx - 1).unwrap().to_string()
}

fn var(script: &str, name: &str) -> String {
    let prefix = format!("typeset -g {name}=");
    script
        .lines()
        .find_map(|l| l.trim().strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("{name} not set by `zhis init`"))
        .to_string()
}

fn parse_delim(script: &str) -> char {
    let raw = var(script, "_zhis_delim");
    let hex = raw
        .trim_start_matches("$'")
        .trim_end_matches('\'')
        .strip_prefix("\\x")
        .unwrap_or_else(|| panic!("unexpected delim literal: {raw}"));
    char::from(u8::from_str_radix(hex, 16).unwrap())
}
