use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use busbar_server::service::*;

type Calls = Arc<Mutex<Vec<(String, Vec<String>)>>>;
type RunFn = dyn Fn(&str, &[&str]) -> Result<String, String> + Send + Sync;

struct Fx {
    host: Host,
    calls: Calls,
    crontab: Arc<Mutex<String>>,
    env: Arc<Mutex<HashMap<String, String>>>,
    run_entries: Arc<Mutex<HashMap<String, String>>>,
    links: Arc<Mutex<(Vec<PathBuf>, Vec<PathBuf>)>>,
    home: PathBuf,
    _root: tempfile::TempDir,
}

fn strs(items: &[&str]) -> HashSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// Every host fact a Go `stubHost` + `setHome` + `redirectInitPaths` + `stubCrontab` swaps.
fn fx(goos: &str, euid: u32, bins: &[&str], dirs: &[&str]) -> Fx {
    let root = tempfile::tempdir().expect("root");
    let home = root.path().join("home");
    fs::create_dir_all(&home).expect("home");
    let mut host = Host::real();
    host.goos = goos.to_owned();
    host.euid = euid;
    host.home = Some(home.clone());
    let bins = strs(bins);
    host.look_path = Box::new(move |n| bins.contains(n));
    let dirs: HashSet<PathBuf> = dirs.iter().map(PathBuf::from).collect();
    host.is_dir = Box::new(move |p| dirs.contains(p));
    host.openrc_service_path = root.path().join("etc/init.d/busbar");
    host.runit_system_dir = root.path().join("etc/sv/busbar");
    host.runit_system_link = root.path().join("var/service/busbar");
    let env: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let e = env.clone();
    host.env = Box::new(move |k| e.lock().expect("env").get(k).cloned());
    let crontab: Arc<Mutex<String>> = Arc::default();
    let (r, w) = (crontab.clone(), crontab.clone());
    host.read_crontab = Box::new(move || r.lock().expect("crontab").clone());
    host.write_crontab = Box::new(move |c| {
        *w.lock().expect("crontab") = c.to_owned();
        Ok(())
    });
    let links: Arc<Mutex<(Vec<PathBuf>, Vec<PathBuf>)>> = Arc::default();
    let (l1, l2) = (links.clone(), links.clone());
    host.symlink = Box::new(move |t, l| {
        l1.lock().expect("links").0.push(l.to_owned());
        std::os::unix::fs::symlink(t, l)
    });
    host.remove = Box::new(move |p| {
        l2.lock().expect("links").1.push(p.to_owned());
        fs::remove_file(p).or_else(|_| fs::remove_dir(p))
    });
    let run_entries: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    host.windows.is_elevated = Box::new(|| true);
    let m = run_entries.clone();
    host.windows.read = Box::new(move |n| Ok(m.lock().expect("reg").get(n).cloned()));
    let m = run_entries.clone();
    host.windows.write = Box::new(move |n, v| {
        m.lock().expect("reg").insert(n.to_owned(), v.to_owned());
        Ok(())
    });
    let m = run_entries.clone();
    host.windows.delete = Box::new(move |n| Ok(m.lock().expect("reg").remove(n).is_some()));
    host.windows.approved = Box::new(|_| Ok(true));
    host.windows.clear_approved = Box::new(|_| Ok(()));
    host.windows_task_user = Box::new(|| "bima".into());
    let mut f = Fx {
        host,
        calls: Arc::default(),
        crontab,
        env,
        run_entries,
        links,
        home,
        _root: root,
    };
    f.run(|_, _| Ok(String::new()));
    f
}

impl Fx {
    /// Replaces the supervisor-command stub; every call is recorded first.
    fn run(&mut self, f: impl Fn(&str, &[&str]) -> Result<String, String> + Send + Sync + 'static) {
        let calls = self.calls.clone();
        let f: Arc<RunFn> = Arc::new(f);
        self.host.run = Arc::new(move |name, args| {
            calls.lock().expect("calls").push((
                name.to_owned(),
                args.iter().map(|a| (*a).to_owned()).collect(),
            ));
            f(name, args)
        });
    }

    fn set_env(&self, key: &str, value: &str) {
        self.env
            .lock()
            .expect("env")
            .insert(key.to_owned(), value.to_owned());
    }

    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().expect("calls").clone()
    }

    fn has_call(&self, name: &str, flag: &str) -> bool {
        self.calls()
            .iter()
            .any(|(n, a)| n == name && a.iter().any(|x| x == flag))
    }

    fn crontab(&self) -> String {
        self.crontab.lock().expect("crontab").clone()
    }

    fn unit(&self) -> PathBuf {
        self.home.join(".config/systemd/user").join(UNIT_NAME)
    }

    fn plist(&self) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist"))
    }

    fn desktop(&self) -> PathBuf {
        self.home.join(".config/autostart/busbar.desktop")
    }

    fn runit_dir(&self) -> PathBuf {
        self.home.join("service/busbar")
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn failing_on(
    op: &'static str,
) -> impl Fn(&str, &[&str]) -> Result<String, String> + Send + Sync + 'static {
    move |_, a| {
        if a.contains(&op) || (op == "start" && a.contains(&"is-active")) {
            Err("boom".into())
        } else {
            Ok(String::new())
        }
    }
}

const EXE: &str = "/usr/local/bin/busbar";

// ---- service_test.go ------------------------------------------------------

// go: internal/service/service_test.go::TestSystemdScope
#[test]
fn go_systemd_scope() {
    let mut f = fx("linux", 1000, &[], &[]);
    f.home.clone_from(&f.home.clone());
    f.host.install(Path::new(EXE), &[]).ok();
    // Every systemctl call goes through the user manager, whatever the operation.
    f.run(|_, _| Ok(String::new()));
    let _ = f.host.systemctl(&["status", UNIT_NAME]);
    let calls = f.calls();
    assert!(
        calls
            .iter()
            .all(|(n, a)| n != "systemctl" || a.first().map(String::as_str) == Some("--user")),
        "{calls:?}"
    );
}

// go: internal/service/service_test.go::TestRenderSystemdUnit
#[test]
fn go_render_systemd_unit() {
    let f = fx("linux", 1000, &[], &[]);
    let unit = f.host.render_systemd_unit(EXE, &args(&["--rtk=true"]));
    for want in [
        "Description=busbar",
        "ExecStart=/usr/local/bin/busbar --rtk=true",
        "WantedBy=default.target",
        "Restart=always",
        "WorkingDirectory=/usr/local/bin",
    ] {
        assert!(unit.contains(want), "unit missing {want:?}:\n{unit}");
    }
    assert!(
        unit.contains("Environment=HOST=127.0.0.1"),
        "systemd service must bind loopback by default:\n{unit}"
    );
    assert!(unit.contains("Restart=always"), "{unit}");

    f.set_env("DATA_DIR", "/data/custom dir");
    let unit = f.host.render_systemd_unit(EXE, &[]);
    assert!(
        unit.contains("Environment=\"DATA_DIR=/data/custom dir\""),
        "{unit}"
    );

    f.set_env("DATA_DIR", "");
    let unit = f.host.render_systemd_unit("/opt/my apps/busbar", &[]);
    assert!(
        unit.contains("ExecStart=\"/opt/my apps/busbar\""),
        "{unit}"
    );
    // WorkingDirectory stays unquoted: systemd reads the value raw.
    assert!(unit.contains("WorkingDirectory=/opt/my apps\n"), "{unit}");
    for (input, want) in [
        ("/usr/local/bin", "/usr/local/bin"),
        ("/opt/my apps", "/opt/my apps"),
        ("/opt/app\\", "/opt/app\\"),
        ("/opt/a\"b", "/opt/a\"b"),
        ("/opt/100%win", "/opt/100%%win"),
    ] {
        assert_eq!(escape_systemd_path(input), want);
    }
    let unit = f.host.render_systemd_unit(EXE, &[]);
    assert!(
        unit.lines()
            .filter(|l| l.starts_with("WorkingDirectory="))
            .all(|l| !l.contains('\\')),
        "WorkingDirectory must be slash-separated: {unit}"
    );
}

// go: internal/service/service_test.go::TestRenderLaunchdPlist
#[test]
fn go_render_launchd_plist() {
    let plist = render_launchd_plist("/Applications/busbar", &args(&["--rtk=true"]));
    for want in [
        "<string>com.busbar.gateway</string>",
        "<string>/Applications/busbar</string>",
        "<string>--rtk=true</string>",
        "<key>RunAtLoad</key>",
        "<key>KeepAlive</key>",
    ] {
        assert!(plist.contains(want), "plist missing {want:?}:\n{plist}");
    }
}

// go: internal/service/service_test.go::TestRenderOpenRCScript
#[test]
fn go_render_openrc_script() {
    let script = render_openrc_script(EXE, &args(&["--rtk=true"]));
    for want in [
        "#!/sbin/openrc-run",
        "command=/usr/local/bin/busbar",
        "command_args=\"--rtk=true\"",
        "command_background=\"yes\"",
        "need net",
    ] {
        assert!(
            script.contains(want),
            "openrc script missing {want:?}:\n{script}"
        );
    }
}

// go: internal/service/service_test.go::TestRenderRunitRun
#[test]
fn go_render_runit_run() {
    let script = render_runit_run(EXE, &args(&["--rtk=true"]));
    assert!(script.starts_with("#!/bin/sh\n"), "{script}");
    assert!(
        script.contains("exec /usr/local/bin/busbar --rtk=true"),
        "{script}"
    );
}

// go: internal/service/service_test.go::TestRenderCronLine
#[test]
fn go_render_cron_line() {
    let line = render_cron_line(EXE, &args(&["--rtk=true"]));
    assert!(
        line.starts_with("@reboot /usr/local/bin/busbar --rtk=true start "),
        "{line}"
    );
    assert!(line.contains(CRON_MARKER), "{line}");
    let desktop = render_autostart_desktop(EXE, &[]);
    for want in [
        "[Desktop Entry]",
        "Exec=/usr/local/bin/busbar start",
        "Terminal=false",
        CRON_MARKER,
    ] {
        assert!(
            desktop.contains(want),
            "desktop entry missing {want:?}:\n{desktop}"
        );
    }
}

// go: internal/service/service_test.go::TestMergeCronEntry
#[test]
fn go_merge_cron_entry() {
    let line = format!("@reboot /bin/busbar start {CRON_MARKER}");
    for (existing, want_dup) in [
        (String::new(), false),
        ("0 * * * * /usr/bin/backup\n".to_owned(), false),
        (
            format!("@reboot /bin/busbar start {CRON_MARKER}\n"),
            true,
        ),
    ] {
        let (merged, dup) = merge_cron_entry(&existing, &line);
        assert_eq!(dup, want_dup, "{existing:?}");
        if !dup {
            assert!(merged.contains(&line), "{merged}");
        }
        if existing.contains("/usr/bin/backup") {
            assert!(merged.contains("/usr/bin/backup"), "{merged}");
        }
    }
}

// go: internal/service/service_test.go::TestStripCronEntries
#[test]
fn go_strip_cron_entries() {
    let existing =
        format!("0 * * * * /usr/bin/backup\n@reboot /bin/busbar start {CRON_MARKER}\n");
    let (content, removed) = strip_cron_entries(&existing);
    assert!(removed);
    assert!(!content.contains(CRON_MARKER), "{content}");
    assert!(content.contains("/usr/bin/backup"), "{content}");
    assert!(
        !strip_cron_entries("0 * * * * /usr/bin/backup\n").1,
        "removed on a foreign crontab"
    );
}

// go: internal/service/service_test.go::TestDetectOverride
#[test]
fn go_detect_override() {
    let f = fx("linux", 1000, &[], &[]);
    f.set_env(BACKEND_OVERRIDE_ENV, "cron");
    assert_eq!(f.host.detect(), Backend::Cron);
    // The retired system scope degrades to the user unit.
    f.set_env(BACKEND_OVERRIDE_ENV, "systemd-system");
    assert_eq!(f.host.detect(), Backend::SystemdUser);
}

// go: internal/service/service_test.go::TestQuoteArg
#[test]
fn go_quote_arg() {
    for (input, want) in [
        ("--rtk=true", "--rtk=true"),
        ("/opt/my apps/busbar", "\"/opt/my apps/busbar\""),
        ("", "''"),
    ] {
        assert_eq!(quote_arg(input), want);
    }
}

// go: internal/service/service_test.go::TestUninstallSystemdUserScopesEveryCall
#[test]
fn go_uninstall_systemd_user_scopes_every_call() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.unit(), "[Unit]\n");
    assert!(f.host.uninstall_systemd().is_some());
    assert!(
        !f.unit().exists(),
        "unit file still present after uninstall"
    );
    let calls = f.calls();
    let ops = ["disable", "daemon-reload", "stop", "reset-failed"];
    assert_eq!(calls.len(), ops.len(), "{calls:?}");
    for (i, op) in ops.iter().enumerate() {
        assert_eq!(calls[i].0, "systemctl");
        assert!(
            calls[i].1.iter().any(|a| a == "--user"),
            "call {i} {:?} missing --user",
            calls[i].1
        );
        assert!(
            calls[i].1.iter().any(|a| a == op),
            "call {i} {:?} missing {op}",
            calls[i].1
        );
    }
}

// go: internal/service/service_test.go::TestUninstallLaunchdUnloadsBeforeRemove
#[test]
fn go_uninstall_launchd_unloads_before_remove() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.plist(), "<plist/>");
    assert!(f.host.uninstall_launchd().is_some());
    assert!(!f.plist().exists());
    let calls = f.calls();
    let first = calls.first().expect("a launchctl call");
    assert!(
        first.0 == "launchctl" && first.1.iter().any(|a| a == "unload"),
        "{calls:?}"
    );
}

// go: internal/service/service_test.go::TestUninstallLaunchdReportsFailureWhenRemovalFails
#[test]
fn go_uninstall_launchd_reports_failure_when_removal_fails() {
    let f = fx("linux", 1000, &[], &[]);
    // A non-empty directory at the plist path: it exists but cannot be removed.
    fs::create_dir_all(f.plist().join("keep")).expect("mkdir");
    assert!(f.host.uninstall_launchd().is_none());
}

// ---- detect ---------------------------------------------------------------

// go: internal/service/service_detect_test.go::TestDetect
#[test]
fn go_detect() {
    struct C(
        &'static str,
        &'static str,
        u32,
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        Backend,
    );
    let sys: &[&str] = &["/run/systemd/system"];
    let cases = [
        C(
            "windows with schtasks",
            "windows",
            0,
            "",
            &["schtasks.exe"],
            &[],
            Backend::WindowsTask,
        ),
        C(
            "windows without schtasks",
            "windows",
            0,
            "",
            &[],
            &[],
            Backend::None,
        ),
        C(
            "darwin always launchd",
            "darwin",
            0,
            "",
            &[],
            &[],
            Backend::Launchd,
        ),
        C(
            "override beats darwin",
            "darwin",
            0,
            "cron",
            &["crontab"],
            &[],
            Backend::Cron,
        ),
        C(
            "override beats windows",
            "windows",
            0,
            "cron",
            &["schtasks.exe", "crontab"],
            &[],
            Backend::Cron,
        ),
        C(
            "generic unix with cron",
            "freebsd",
            0,
            "",
            &["crontab"],
            &[],
            Backend::Cron,
        ),
        C(
            "generic unix without cron",
            "freebsd",
            0,
            "",
            &[],
            &[],
            Backend::None,
        ),
        C(
            "systemd as root stays user",
            "linux",
            0,
            "",
            &["systemctl"],
            sys,
            Backend::SystemdUser,
        ),
        C(
            "systemd as user",
            "linux",
            1000,
            "",
            &["systemctl"],
            sys,
            Backend::SystemdUser,
        ),
        C(
            "stray systemctl shim",
            "linux",
            0,
            "",
            &["systemctl", "openrc-run"],
            &[],
            Backend::OpenRc,
        ),
        C(
            "openrc via rc-service",
            "linux",
            0,
            "",
            &["rc-service"],
            &[],
            Backend::OpenRc,
        ),
        C(
            "openrc without root",
            "linux",
            1000,
            "",
            &["rc-service", "crontab"],
            &[],
            Backend::OpenRc,
        ),
        C("runit via sv", "linux", 0, "", &["sv"], &[], Backend::Runit),
        C(
            "runit via dir",
            "linux",
            0,
            "",
            &[],
            &["/run/runit"],
            Backend::Runit,
        ),
        C(
            "cron last",
            "linux",
            0,
            "",
            &["crontab"],
            &[],
            Backend::Cron,
        ),
        C("nothing", "linux", 0, "", &[], &[], Backend::None),
        C(
            "systemd outranks all",
            "linux",
            0,
            "",
            &["systemctl", "openrc-run", "sv", "crontab"],
            sys,
            Backend::SystemdUser,
        ),
        C(
            "openrc outranks runit and cron",
            "linux",
            0,
            "",
            &["openrc-run", "sv", "crontab"],
            &[],
            Backend::OpenRc,
        ),
        C(
            "override systemd-user",
            "linux",
            0,
            "systemd-user",
            &[],
            &[],
            Backend::SystemdUser,
        ),
        C(
            "override launchd on linux",
            "linux",
            0,
            "launchd",
            &[],
            &[],
            Backend::Launchd,
        ),
        C(
            "override openrc",
            "linux",
            0,
            "openrc",
            &[],
            &[],
            Backend::OpenRc,
        ),
        C(
            "override runit",
            "linux",
            0,
            "runit",
            &[],
            &[],
            Backend::Runit,
        ),
        C("override cron", "linux", 0, "cron", &[], &[], Backend::Cron),
        C(
            "systemd alias as root",
            "linux",
            0,
            "systemd",
            &[],
            &[],
            Backend::SystemdUser,
        ),
        C(
            "systemd alias as user",
            "linux",
            1000,
            "systemd",
            &[],
            &[],
            Backend::SystemdUser,
        ),
        C(
            "system alias as root",
            "linux",
            0,
            "system",
            &[],
            &[],
            Backend::SystemdUser,
        ),
        C(
            "system alias as user",
            "linux",
            1000,
            "system",
            &[],
            &[],
            Backend::SystemdUser,
        ),
        C(
            "unknown override ignored",
            "linux",
            0,
            "nonsense",
            &["crontab"],
            &[],
            Backend::Cron,
        ),
        C(
            "override trimmed",
            "linux",
            0,
            "  cron  ",
            &[],
            &[],
            Backend::Cron,
        ),
    ];
    for C(name, goos, euid, over, bins, dirs, want) in cases {
        let f = fx(goos, euid, bins, dirs);
        f.set_env(BACKEND_OVERRIDE_ENV, over);
        assert_eq!(f.host.detect(), want, "{name}");
    }
}

// go: internal/service/service_detect_test.go::TestHasSystemdRequiresTheRuntimeDirectory
#[test]
fn go_has_systemd_requires_the_runtime_directory() {
    let sys: &[&str] = &["/run/systemd/system"];
    for (bins, dirs, want) in [
        (&["systemctl"][..], sys, true),
        (&["systemctl"][..], &[][..], false),
        (&[][..], sys, false),
    ] {
        assert_eq!(fx("linux", 1000, bins, dirs).host.has_systemd(), want);
    }
}

// go: internal/service/service_detect_test.go::TestHasOpenRC
#[test]
fn go_has_open_rc() {
    let has = |bins: &[&str]| {
        let f = fx("linux", 1000, bins, &[]);
        (f.host.look_path)("openrc-run") || (f.host.look_path)("rc-service")
    };
    assert!(has(&["openrc-run"]) && has(&["rc-service"]));
    assert!(!has(&["rc-update"]) && !has(&[]));
    // detect() agrees: only the two openrc binaries select the backend.
    assert_eq!(
        fx("linux", 1000, &["rc-update"], &[]).host.detect(),
        Backend::None
    );
}

// go: internal/service/service_detect_test.go::TestHasRunit
#[test]
fn go_has_runit() {
    assert!(fx("linux", 1000, &["sv"], &[]).host.has_runit());
    assert!(fx("linux", 1000, &[], &["/run/runit"]).host.has_runit());
    assert!(!fx("linux", 1000, &[], &[]).host.has_runit());
}

// go: internal/service/service_detect_test.go::TestHasCron
#[test]
fn go_has_cron() {
    assert_eq!(
        fx("linux", 1000, &["crontab"], &[]).host.detect(),
        Backend::Cron
    );
    assert_eq!(fx("linux", 1000, &[], &[]).host.detect(), Backend::None);
}

// ---- dispatch -------------------------------------------------------------

// go: internal/service/service_dispatch_test.go::TestInstallDispatchesToEveryBackend
#[test]
fn go_install_dispatches_to_every_backend() {
    struct C(
        &'static str,
        &'static str,
        u32,
        &'static str,
        &'static [&'static str],
        Option<Backend>,
    );
    let cases = [
        C("no backend found", "linux", 1000, "", &[], None),
        C(
            "systemd-user",
            "linux",
            1000,
            "systemd-user",
            &[],
            Some(Backend::SystemdUser),
        ),
        C("launchd", "darwin", 1000, "", &[], Some(Backend::Launchd)),
        C("openrc", "linux", 0, "openrc", &[], Some(Backend::OpenRc)),
        C("runit", "linux", 1000, "runit", &[], Some(Backend::Runit)),
        C("cron", "linux", 1000, "cron", &[], Some(Backend::Cron)),
        C(
            "windows scheduled task",
            "windows",
            1000,
            "",
            &["schtasks.exe"],
            Some(Backend::WindowsTask),
        ),
    ];
    for C(name, goos, euid, over, bins, want) in cases {
        let f = fx(goos, euid, bins, &[]);
        fs::create_dir_all(f.host.openrc_service_path.parent().expect("parent")).expect("mkdir");
        f.set_env(BACKEND_OVERRIDE_ENV, over);
        let result = f.host.install(Path::new(EXE), &args(&["--rtk=true"]));
        let Some(want) = want else {
            assert!(result.is_err(), "{name}");
            continue;
        };
        let info = result.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(info.backend, want, "{name}");
        let file = match want {
            Backend::SystemdUser => Some(f.unit()),
            Backend::Launchd => Some(f.plist()),
            Backend::OpenRc => Some(f.host.openrc_service_path.clone()),
            Backend::Runit => Some(f.runit_dir().join("run")),
            Backend::Cron => Some(f.desktop()),
            _ => None,
        };
        if let Some(file) = file {
            assert!(file.exists(), "{name}: did not write {}", file.display());
        }
    }
}

// go: internal/service/service_dispatch_test.go::TestUninstallReportsWhenNothingIsInstalled
#[test]
fn go_uninstall_reports_when_nothing_is_installed() {
    let f = fx("linux", 1000, &[], &[]);
    assert!(matches!(
        f.host.uninstall(),
        Err(ServiceError::NotInstalled)
    ));
}

// go: internal/service/service_dispatch_test.go::TestUninstallRemovesEveryBackendItFinds
#[test]
fn go_uninstall_removes_every_backend_it_finds() {
    let f = fx("linux", 1000, &[], &[]);
    *f.crontab.lock().expect("crontab") = render_cron_line(EXE, &[]) + "\n";
    write(&f.unit(), "[Unit]\n");
    write(&f.plist(), "<plist/>");
    let removed = f.host.uninstall().expect("uninstall");
    let got: HashSet<_> = removed.iter().map(|i| i.backend).collect();
    for want in [Backend::SystemdUser, Backend::Launchd, Backend::Cron] {
        assert!(
            got.contains(&want),
            "did not report removing {want}: {removed:?}"
        );
    }
}

// go: internal/service/service_dispatch_test.go::TestStatusReportsTheInstalledBackend
#[test]
fn go_status_reports_the_installed_backend() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.unit(), "[Unit]\n");
    assert_eq!(
        f.host.status().map(|i| i.backend),
        Some(Backend::SystemdUser)
    );

    let f = fx("linux", 1000, &[], &[]);
    write(&f.plist(), "<plist/>");
    assert_eq!(f.host.status().map(|i| i.backend), Some(Backend::Launchd));

    let f = fx("linux", 1000, &[], &[]);
    write(&f.host.openrc_service_path, "#!/sbin/openrc-run\n");
    assert_eq!(f.host.status().map(|i| i.backend), Some(Backend::OpenRc));

    let f = fx("linux", 1000, &[], &[]);
    write(&f.runit_dir().join("run"), "#!/bin/sh\n");
    assert_eq!(f.host.status().map(|i| i.backend), Some(Backend::Runit));

    let f = fx("linux", 1000, &[], &[]);
    *f.crontab.lock().expect("crontab") = render_cron_line(EXE, &[]) + "\n";
    assert_eq!(f.host.status().map(|i| i.backend), Some(Backend::Cron));

    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, a| {
        Ok(if a.contains(&"/query") {
            format!("{SERVICE_NAME}  Ready")
        } else {
            String::new()
        })
    });
    assert_eq!(
        f.host.status().map(|i| i.backend),
        Some(Backend::WindowsTask)
    );

    assert_eq!(fx("linux", 1000, &[], &[]).host.status(), None);
}

// ---- conditions -----------------------------------------------------------

// go: internal/service/service_conditions_test.go::TestTryEnableLinger
#[test]
fn go_try_enable_linger() {
    let linger = |sudo: &str, user: &str| {
        let f = fx("linux", 1000, &[], &[]);
        f.set_env("SUDO_USER", sudo);
        f.set_env("USER", user);
        f.host.try_enable_linger();
        f.calls()
    };
    let calls = linger("alice", "root");
    assert!(
        calls
            .iter()
            .any(|(n, a)| n == "loginctl" && a.contains(&"alice".to_owned())),
        "prefers SUDO_USER: {calls:?}"
    );
    let calls = linger("", "bob");
    assert!(
        calls
            .iter()
            .any(|(n, a)| n == "loginctl" && a.contains(&"bob".to_owned())),
        "falls back to USER: {calls:?}"
    );
    assert!(
        linger("", "").iter().all(|(n, _)| n != "loginctl"),
        "does nothing without a user"
    );
}

// go: internal/service/service_conditions_test.go::TestHomeScopedPathsWithoutHome
#[test]
fn go_home_scoped_paths_without_home() {
    let mut f = fx("linux", 1000, &[], &[]);
    f.host.home = None;
    assert_eq!(f.host.user_unit_path(), None);
    assert_eq!(f.host.autostart_desktop_path(), None);
}

// go: internal/service/service_conditions_test.go::TestInstallLaunchdWithoutHome
#[test]
fn go_install_launchd_without_home() {
    let mut f = fx("darwin", 1000, &[], &[]);
    f.host.home = None;
    assert!(
        f.host
            .install_launchd("/Applications/busbar", &[])
            .is_err()
    );
}

// go: internal/service/service_conditions_test.go::TestInstallSystemdUserWithoutHome
#[test]
fn go_install_systemd_user_without_home() {
    let mut f = fx("linux", 1000, &[], &[]);
    f.host.home = None;
    assert!(f.host.install_systemd(EXE, &[]).is_err());
    assert_eq!(f.host.user_unit_path(), None);
}

// go: internal/service/service_conditions_test.go::TestInstallCronWithoutHomeStillWritesTheCrontab
#[test]
fn go_install_cron_without_home_still_writes_the_crontab() {
    let mut f = fx("linux", 1000, &[], &[]);
    f.host.home = None;
    let info = f.host.install_cron(EXE, &[]).expect("install_cron");
    assert!(info.enabled);
    assert_eq!(info.path, "crontab (@reboot)");
    assert!(!f.crontab().is_empty(), "no crontab entry written");
}

// ---- systemd --------------------------------------------------------------

// go: internal/service/service_backends_systemd_test.go::TestInstallSystemdUserWritesAndEnablesUnit
#[test]
fn go_install_systemd_user_writes_and_enables_unit() {
    let f = fx("linux", 1000, &[], &[]);
    let info = f
        .host
        .install_systemd(EXE, &args(&["--rtk=true"]))
        .expect("install");
    assert!(f.unit().exists());
    assert!(
        info.backend == Backend::SystemdUser && info.enabled && info.active,
        "{info:?}"
    );
    assert_eq!(info.path, f.unit().to_string_lossy());
    assert!(
        fs::read_to_string(f.unit())
            .expect("unit")
            .contains("WantedBy=default.target")
    );
    for (n, a) in f.calls() {
        if n == "systemctl" {
            assert!(
                a.iter().any(|x| x == "--user"),
                "systemctl call {a:?} missing --user"
            );
        }
    }
}

// go: internal/service/service_backends_systemd_test.go::TestInstallSystemdErrorPaths
#[test]
fn go_install_systemd_error_paths() {
    for (fail_on, want_err) in [("daemon-reload", true), ("enable", true), ("start", false)] {
        let mut f = fx("linux", 1000, &[], &[]);
        f.run(failing_on(fail_on));
        let result = f.host.install_systemd(EXE, &[]);
        assert_eq!(result.is_err(), want_err, "{fail_on}");
        if let Ok(info) = result {
            assert!(info.enabled, "enable succeeded");
            assert!(
                !info.active,
                "start failed and the polled state is inactive"
            );
        }
    }
}

// go: internal/service/service_backends_systemd_test.go::TestStatusSystemdUser
#[test]
fn go_status_systemd_user() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.unit(), "[Unit]\n");
    let info = f.host.status_systemd().expect("status");
    assert!(
        info.backend == Backend::SystemdUser && info.enabled && info.active,
        "{info:?}"
    );

    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.unit(), "[Unit]\n");
    f.run(|_, _| Err("inactive".into()));
    let info = f.host.status_systemd().expect("status");
    assert!(!info.enabled && !info.active, "{info:?}");
}

// go: internal/service/service_backends_systemd_test.go::TestControlSystemd
#[test]
fn go_control_systemd() {
    let f = fx("linux", 1000, &[], &[]);
    f.host
        .control_systemd("start")
        .expect("start waits for active");
    let mut f = fx("linux", 1000, &[], &[]);
    f.run(|_, a| {
        if a.contains(&"is-active") {
            Err("inactive".into())
        } else {
            Ok(String::new())
        }
    });
    f.host
        .control_systemd("stop")
        .expect("stop waits for the unit to leave active");
    let f = fx("linux", 1000, &[], &[]);
    assert!(f.host.control_systemd("explode").is_err());
}

// go: internal/service/service_backends_systemd_test.go::TestInstallSystemdEnablesLingerOnBothPaths
#[test]
fn go_install_systemd_enables_linger_on_both_paths() {
    for fail_on in ["", "start"] {
        let mut f = fx("linux", 1000, &[], &[]);
        f.set_env("USER", "bima");
        f.run(move |n, a| {
            if n == "loginctl" || fail_on.is_empty() || !a.contains(&fail_on) {
                Ok(String::new())
            } else {
                Err("boom".into())
            }
        });
        f.host.install_systemd(EXE, &[]).expect("install");
        assert!(
            f.has_call("loginctl", "enable-linger"),
            "{fail_on:?}: {:?}",
            f.calls()
        );
    }
}

// go: internal/service/service_backends_systemd_test.go::TestSystemdUnitAcceptedBySystemd
#[test]
fn go_systemd_unit_accepted_by_systemd() {
    let Ok(analyze) = which("systemd-analyze") else {
        eprintln!("systemd-analyze not installed; skipping");
        return;
    };
    let exe = std::env::current_exe().expect("test binary");
    let f = fx("linux", 1000, &[], &[]);
    f.set_env("DATA_DIR", "/data/custom dir");
    let dir = tempfile::tempdir().expect("dir");
    let unit = dir.path().join(UNIT_NAME);
    fs::write(
        &unit,
        f.host
            .render_systemd_unit(&exe.to_string_lossy(), &args(&["--rtk=true"])),
    )
    .expect("write");
    let out = Command::new(analyze)
        .arg("verify")
        .arg(&unit)
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "systemd-analyze rejected the unit:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn which(name: &str) -> Result<PathBuf, ()> {
    std::env::split_paths(&std::env::var_os("PATH").ok_or(())?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .ok_or(())
}

// ---- launchd --------------------------------------------------------------

// go: internal/service/service_backends_launchd_test.go::TestInstallLaunchdWritesPlistAndLoads
#[test]
fn go_install_launchd_writes_plist_and_loads() {
    let f = fx("darwin", 1000, &[], &[]);
    let info = f
        .host
        .install_launchd("/Applications/busbar", &args(&["--rtk=true"]))
        .expect("install");
    assert!(f.plist().exists());
    assert!(
        info.backend == Backend::Launchd && info.enabled && info.active,
        "{info:?}"
    );
    let calls = f.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[0].1.contains(&"unload".to_owned()) && calls[1].1.contains(&"load".to_owned()),
        "{calls:?}"
    );
}

// go: internal/service/service_backends_launchd_test.go::TestInstallLaunchdLoadFailure
#[test]
fn go_install_launchd_load_failure() {
    let mut f = fx("darwin", 1000, &[], &[]);
    f.run(|_, a| {
        if a.contains(&"load") {
            Err("load failed".into())
        } else {
            Ok(String::new())
        }
    });
    assert!(
        f.host
            .install_launchd("/Applications/busbar", &[])
            .is_err()
    );
}

// go: internal/service/service_backends_launchd_test.go::TestLaunchdPlistPathNeedsHome
#[test]
fn go_launchd_plist_path_needs_home() {
    let mut f = fx("darwin", 1000, &[], &[]);
    f.host.home = None;
    assert_eq!(f.host.launchd_plist_path(), None);
}

// go: internal/service/service_backends_launchd_test.go::TestStatusLaunchd
#[test]
fn go_status_launchd() {
    let mut f = fx("darwin", 1000, &[], &[]);
    write(&f.plist(), "<plist/>");
    f.run(|_, _| Ok(format!("{LAUNCHD_LABEL}\t0\tcom.busbar.gateway")));
    let info = f.host.status_launchd().expect("status");
    assert!(info.enabled && info.active, "{info:?}");

    let mut f = fx("darwin", 1000, &[], &[]);
    write(&f.plist(), "<plist/>");
    f.run(|_, _| Err("not found".into()));
    assert!(!f.host.status_launchd().expect("status").active);

    let mut f = fx("darwin", 1000, &[], &[]);
    assert!(f.host.status_launchd().is_none(), "no plist");
    f.host.home = None;
    assert!(f.host.status_launchd().is_none(), "no home");
}

// go: internal/service/service_backends_launchd_test.go::TestControlLaunchd
#[test]
fn go_control_launchd() {
    let f = fx("darwin", 1000, &[], &[]);
    f.host.control_launchd("start").expect("start");
    let calls = f.calls();
    assert!(
        calls.len() == 1 && calls[0].1.contains(&"load".to_owned()),
        "{calls:?}"
    );

    let mut f = fx("darwin", 1000, &[], &[]);
    f.run(|_, a| {
        if a.contains(&"load") {
            Err("service already loaded".into())
        } else {
            Ok(String::new())
        }
    });
    f.host
        .control_launchd("start")
        .expect("start kicks an already loaded job");
    let calls = f.calls();
    assert!(
        calls.len() == 2 && calls[1].1.contains(&"start".to_owned()),
        "{calls:?}"
    );

    let f = fx("darwin", 1000, &[], &[]);
    f.host.control_launchd("stop").expect("stop");
    let calls = f.calls();
    assert!(
        calls.len() == 1 && calls[0].1.contains(&"unload".to_owned()),
        "{calls:?}"
    );
    assert!(
        !calls[0].1.contains(&"-w".to_owned()),
        "stop must not disable the job"
    );

    let f = fx("darwin", 1000, &[], &[]);
    f.host.control_launchd("restart").expect("restart");
    let calls = f.calls();
    assert!(
        calls.len() == 2
            && calls[0].1.contains(&"unload".to_owned())
            && calls[1].1.contains(&"load".to_owned()),
        "{calls:?}"
    );

    assert!(
        fx("darwin", 1000, &[], &[])
            .host
            .control_launchd("explode")
            .is_err()
    );
    let mut f = fx("darwin", 1000, &[], &[]);
    f.host.home = None;
    assert!(f.host.control_launchd("start").is_err());
}

/// A tiny plist reader: the `<dict>` of keys to strings, booleans and string arrays.
fn parse_plist(data: &str) -> (HashMap<String, String>, HashMap<String, Vec<String>>) {
    fn unescape(s: &str) -> String {
        s.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }
    let mut scalars = HashMap::new();
    let mut arrays: HashMap<String, Vec<String>> = HashMap::new();
    let mut key = String::new();
    let mut in_array = false;
    for line in data.lines().map(str::trim) {
        if let Some(k) = line
            .strip_prefix("<key>")
            .and_then(|l| l.strip_suffix("</key>"))
        {
            key = k.to_owned();
        } else if line == "<array>" {
            in_array = true;
            arrays.entry(key.clone()).or_default();
        } else if line == "</array>" {
            in_array = false;
        } else if let Some(v) = line
            .strip_prefix("<string>")
            .and_then(|l| l.strip_suffix("</string>"))
        {
            if in_array {
                arrays.entry(key.clone()).or_default().push(unescape(v));
            } else {
                scalars.insert(key.clone(), unescape(v));
            }
        } else if line == "<true/>" || line == "<false/>" {
            scalars.insert(key.clone(), (line == "<true/>").to_string());
        }
    }
    (scalars, arrays)
}

// go: internal/service/service_backends_launchd_test.go::TestLaunchdPlistRoundTripsThroughXMLParser
#[test]
fn go_launchd_plist_round_trips_through_xml_parser() {
    let exe = "/Applications/busbar";
    let args_ = args(&["--rtk=true", "--name=A & B <c> \"d\""]);
    let plist = render_launchd_plist(exe, &args_);
    assert!(plist.contains("<plist version=\"1.0\">"));
    let (scalars, arrays) = parse_plist(&plist);
    assert_eq!(scalars["Label"], LAUNCHD_LABEL);
    assert_eq!(scalars["RunAtLoad"], "true");
    assert_eq!(scalars["KeepAlive"], "true");
    let mut want = vec![exe.to_owned()];
    want.extend(args_);
    assert_eq!(arrays["ProgramArguments"], want, "escaping must round-trip");
}

// go: internal/service/service_backends_launchd_test.go::TestLaunchdPlistAcceptedByValidator
#[test]
fn go_launchd_plist_accepted_by_validator() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("agent.plist");
    fs::write(
        &path,
        render_launchd_plist(
            "/Applications/busbar",
            &args(&["--rtk=true", "--name=A & B"]),
        ),
    )
    .expect("write");
    if let Ok(plutil) = which("plutil") {
        assert!(
            Command::new(plutil)
                .arg("-lint")
                .arg(&path)
                .status()
                .expect("run")
                .success()
        );
    } else if let Ok(xmllint) = which("xmllint") {
        let out = Command::new(xmllint)
            .args(["--noout", "--nonet"])
            .arg(&path)
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

// ---- cron -----------------------------------------------------------------

// go: internal/service/service_backends_cron_test.go::TestInstallCronWritesEntryAndDesktopFile
#[test]
fn go_install_cron_writes_entry_and_desktop_file() {
    let f = fx("linux", 1000, &[], &[]);
    let info = f
        .host
        .install_cron(EXE, &args(&["--rtk=true"]))
        .expect("install");
    assert!(info.backend == Backend::Cron && info.enabled);
    assert!(
        f.crontab().contains(CRON_MARKER) && f.crontab().contains("@reboot"),
        "{}",
        f.crontab()
    );
    assert!(f.desktop().exists());
}

// go: internal/service/service_backends_cron_test.go::TestInstallCronIsIdempotent
#[test]
fn go_install_cron_is_idempotent() {
    let f = fx("linux", 1000, &[], &[]);
    *f.crontab.lock().expect("crontab") = format!(
        "0 * * * * /usr/bin/backup\n{}\n",
        render_cron_line(EXE, &[])
    );
    f.host.install_cron(EXE, &[]).expect("install");
    assert_eq!(
        f.crontab().matches(CRON_MARKER).count(),
        1,
        "{}",
        f.crontab()
    );
    assert!(f.crontab().contains("/usr/bin/backup"));
}

// go: internal/service/service_backends_cron_test.go::TestInstallCronWriteFailure
#[test]
fn go_install_cron_write_failure() {
    let mut f = fx("linux", 1000, &[], &[]);
    f.host.write_crontab = Box::new(|_| Err("crontab denied".into()));
    assert!(f.host.install_cron(EXE, &[]).is_err());
}

// go: internal/service/service_backends_cron_test.go::TestStatusCron
#[test]
fn go_status_cron() {
    let f = fx("linux", 1000, &[], &[]);
    *f.crontab.lock().expect("crontab") = render_cron_line(EXE, &[]) + "\n";
    let info = f.host.status_cron().expect("status");
    assert_eq!(
        (info.backend, info.path.as_str()),
        (Backend::Cron, "crontab (@reboot)")
    );

    let f = fx("linux", 1000, &[], &[]);
    write(&f.desktop(), &render_autostart_desktop(EXE, &[]));
    assert_eq!(
        f.host.status_cron().expect("status").path,
        f.desktop().to_string_lossy()
    );

    assert!(fx("linux", 1000, &[], &[]).host.status_cron().is_none());
}

// go: internal/service/service_backends_cron_test.go::TestUninstallCron
#[test]
fn go_uninstall_cron() {
    let f = fx("linux", 1000, &[], &[]);
    *f.crontab.lock().expect("crontab") = format!(
        "0 * * * * /usr/bin/backup\n{}\n",
        render_cron_line(EXE, &[])
    );
    write(&f.desktop(), &render_autostart_desktop(EXE, &[]));
    assert!(f.host.uninstall_cron().is_some());
    assert!(
        !f.crontab().contains(CRON_MARKER) && f.crontab().contains("/usr/bin/backup"),
        "{}",
        f.crontab()
    );
    assert!(!f.desktop().exists());

    let f = fx("linux", 1000, &[], &[]);
    write(&f.desktop(), "[Desktop Entry]\nExec=someone-elses-app\n");
    assert!(
        f.host.uninstall_cron().is_none(),
        "a file this module does not own"
    );
    assert!(f.desktop().exists());

    assert!(fx("linux", 1000, &[], &[]).host.uninstall_cron().is_none());

    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.desktop(), &render_autostart_desktop(EXE, &[]));
    f.host.remove = Box::new(|_| Err(std::io::Error::other("permission denied")));
    assert!(
        f.host.uninstall_cron().is_none(),
        "a desktop entry that survived removal"
    );
    assert!(f.desktop().exists());
}

// go: internal/service/service_backends_cron_test.go::TestCronLineHasRebootSchedule
#[test]
fn go_cron_line_has_reboot_schedule() {
    let line = render_cron_line(EXE, &args(&["--rtk=true"]));
    assert!(
        line.starts_with("@reboot ") && line.ends_with(CRON_MARKER),
        "{line}"
    );
    let command = line
        .trim_start_matches("@reboot ")
        .trim_end_matches(CRON_MARKER)
        .trim();
    assert!(!command.is_empty());
    assert!(
        command.contains("--rtk=true start"),
        "global flags before `start`: {command}"
    );
}

// go: internal/service/service_backends_cron_test.go::TestAutostartDesktopIsAValidEntry
#[test]
fn go_autostart_desktop_is_a_valid_entry() {
    let entry = render_autostart_desktop(EXE, &args(&["--rtk=true"]));
    let mut keys = HashMap::new();
    let mut first_section = String::new();
    for line in entry
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        if line.starts_with('[') && line.ends_with(']') {
            if first_section.is_empty() {
                first_section = line.trim_matches(['[', ']']).to_owned();
            }
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("not key=value: {line:?}"));
        keys.insert(k.to_owned(), v.to_owned());
    }
    assert_eq!(first_section, "Desktop Entry");
    assert_eq!(keys["Type"], "Application");
    assert!(!keys["Name"].is_empty());
    assert!(
        keys["Exec"].contains("--rtk=true start"),
        "{}",
        keys["Exec"]
    );
    assert_eq!(keys["Terminal"], "false");
    assert!(entry.contains(CRON_MARKER));
    if let Ok(validate) = which("desktop-file-validate") {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("busbar.desktop");
        fs::write(&path, &entry).expect("write");
        assert!(
            Command::new(validate)
                .arg(&path)
                .status()
                .expect("run")
                .success()
        );
    }
}

// ---- control --------------------------------------------------------------

// go: internal/service/service_control_test.go::TestControlDispatchesToTheInstalledBackend
#[test]
fn go_control_dispatches_to_the_installed_backend() {
    let f = fx("linux", 1000, &[], &[]);
    assert!(
        matches!(f.host.start(), Err(ServiceError::NotInstalled)),
        "nothing installed"
    );

    let f = fx("linux", 1000, &[], &[]);
    *f.crontab.lock().expect("crontab") = render_cron_line(EXE, &[]) + "\n";
    assert!(
        matches!(f.host.start(), Err(ServiceError::NoSupervisor)),
        "cron has no supervisor"
    );

    let f = fx("linux", 1000, &[], &[]);
    write(&f.unit(), "[Unit]\n");
    f.host.restart().expect("restart");
    assert!(f.has_call("systemctl", "restart"), "{:?}", f.calls());

    let f = fx("linux", 1000, &[], &[]);
    write(&f.plist(), "<plist/>");
    f.host.stop().expect("stop");
    assert!(f.has_call("launchctl", "unload"), "{:?}", f.calls());

    let f = fx("linux", 1000, &[], &[]);
    write(&f.host.openrc_service_path, "#!/sbin/openrc-run\n");
    f.host.start().expect("start");
    assert!(f.has_call("rc-service", "start"), "{:?}", f.calls());

    let f = fx("linux", 1000, &[], &[]);
    write(&f.runit_dir().join("run"), "#!/bin/sh\n");
    f.host.start().expect("start");
    assert!(f.has_call("sv", "start"), "{:?}", f.calls());

    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, a| {
        Ok(if a.contains(&"/query") {
            format!("{SERVICE_NAME}  Ready")
        } else {
            String::new()
        })
    });
    f.host.start().expect("start");
    assert!(f.has_call("schtasks.exe", "/run"), "{:?}", f.calls());
}

// go: internal/service/service_control_test.go::TestCommandLineQuotesEveryPart
#[test]
fn go_command_line_quotes_every_part() {
    for (exe, a, want) in [
        (
            "/usr/local/bin/busbar",
            args(&["--rtk=true"]),
            "/usr/local/bin/busbar --rtk=true",
        ),
        (
            "/opt/my apps/busbar",
            vec![],
            "\"/opt/my apps/busbar\"",
        ),
        ("/bin/busbar", args(&[""]), "/bin/busbar ''"),
    ] {
        assert_eq!(command_line(exe, &a), want);
    }
}

// go: internal/service/service_control_test.go::TestEscapeXML
#[test]
fn go_escape_xml() {
    // Escaping is observable through the plist: each special character is entity-encoded.
    let plist = render_launchd_plist("/x", &args(&["a&b", "<tag>", "\"quoted\"", "plain"]));
    for want in [
        "a&amp;b",
        "&lt;tag&gt;",
        "&quot;quoted&quot;",
        "<string>plain</string>",
    ] {
        assert!(plist.contains(want), "{plist}");
    }
}

// go: internal/service/service_control_test.go::TestOpenRCArgs
#[test]
fn go_open_rc_args() {
    let script = render_openrc_script(EXE, &args(&["--rtk=true", "/opt/my apps"]));
    assert!(
        script.contains("--rtk=true") && script.contains("'/opt/my apps'"),
        "{script}"
    );
}

// ---- openrc / runit -------------------------------------------------------

// go: internal/service/service_backends_init_test.go::TestInstallOpenRCNeedsRoot
#[test]
fn go_install_open_rc_needs_root() {
    let f = fx("linux", 1000, &[], &[]);
    assert!(
        f.host.install_openrc(EXE, &[]).is_err(),
        "must refuse without root"
    );
    assert_eq!(f.crontab(), "", "no crontab fallback");
}

fn openrc_root() -> Fx {
    let f = fx("linux", 0, &[], &[]);
    fs::create_dir_all(f.host.openrc_service_path.parent().expect("parent")).expect("mkdir");
    f
}

// go: internal/service/service_backends_init_test.go::TestInstallOpenRCAsRoot
#[test]
fn go_install_open_rc_as_root() {
    let f = openrc_root();
    let info = f
        .host
        .install_openrc(EXE, &args(&["--rtk=true"]))
        .expect("install");
    assert!(f.host.openrc_service_path.exists());
    assert!(
        info.backend == Backend::OpenRc && info.enabled && info.active,
        "{info:?}"
    );
    assert!(
        f.has_call("rc-update", "add") && f.has_call("rc-service", "start"),
        "{:?}",
        f.calls()
    );
}

// go: internal/service/service_backends_init_test.go::TestInstallOpenRCRootErrorPaths
#[test]
fn go_install_open_rc_root_error_paths() {
    for (fail_on, want_err) in [("rc-update", true), ("rc-service", false)] {
        let mut f = openrc_root();
        f.run(move |n, _| {
            if n == fail_on {
                Err("boom".into())
            } else {
                Ok(String::new())
            }
        });
        let result = f.host.install_openrc(EXE, &[]);
        assert_eq!(result.is_err(), want_err, "{fail_on}");
        if let Ok(info) = result {
            assert!(!info.active, "{info:?}");
        }
    }
}

// go: internal/service/service_backends_init_test.go::TestStatusOpenRC
#[test]
fn go_status_open_rc() {
    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.host.openrc_service_path, "#!/sbin/openrc-run\n");
    f.run(|_, _| Ok("status: started".into()));
    let info = f.host.status_openrc().expect("status");
    assert!(info.backend == Backend::OpenRc && info.active);

    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.host.openrc_service_path, "#!/sbin/openrc-run\n");
    f.run(|_, _| Ok("status: stopped".into()));
    assert!(!f.host.status_openrc().expect("present").active);

    assert!(fx("linux", 1000, &[], &[]).host.status_openrc().is_none());
}

// go: internal/service/service_backends_init_test.go::TestUninstallOpenRC
#[test]
fn go_uninstall_open_rc() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.host.openrc_service_path, "#!/sbin/openrc-run\n");
    assert!(f.host.uninstall_openrc().is_some());
    assert!(!f.host.openrc_service_path.exists());
    assert!(
        f.has_call("rc-service", "stop") && f.has_call("rc-update", "del"),
        "{:?}",
        f.calls()
    );

    assert!(
        fx("linux", 1000, &[], &[])
            .host
            .uninstall_openrc()
            .is_none(),
        "nothing installed"
    );

    let f = fx("linux", 1000, &[], &[]);
    fs::create_dir_all(f.host.openrc_service_path.join("keep")).expect("mkdir");
    assert!(
        f.host.uninstall_openrc().is_none(),
        "removal failure is not success"
    );
}

// go: internal/service/service_backends_init_test.go::TestControlOpenRC
#[test]
fn go_control_open_rc() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.host.openrc_service_path, "#!/sbin/openrc-run\n");
    f.host.restart().expect("restart");
    let calls = f.calls();
    let restarts: Vec<_> = calls
        .iter()
        .filter(|(n, a)| n == "rc-service" && a.contains(&"restart".to_owned()))
        .collect();
    assert!(
        restarts.len() == 1 && restarts[0].1[0] == "busbar",
        "{calls:?}"
    );
}

// go: internal/service/service_backends_init_test.go::TestRunitServiceDirAndTarget
#[test]
fn go_runit_service_dir_and_target() {
    let f = fx("linux", 0, &[], &[]);
    assert_eq!(
        f.host.runit_service_dir(),
        Some(f.host.runit_system_dir.clone())
    );
    assert_eq!(f.host.runit_target(), "busbar");
    let f = fx("linux", 1000, &[], &[]);
    assert_eq!(f.host.runit_service_dir(), Some(f.runit_dir()));
    assert_eq!(f.host.runit_target(), f.runit_dir().to_string_lossy());
    assert_eq!(Backend::parse("openrc"), Some(Backend::OpenRc));
    assert_eq!(Backend::parse("runit"), Some(Backend::Runit));
}

// go: internal/service/service_backends_init_test.go::TestInstallRunitUser
#[test]
fn go_install_runit_user() {
    let f = fx("linux", 1000, &[], &[]);
    let info = f
        .host
        .install_runit(EXE, &args(&["--rtk=true"]))
        .expect("install");
    assert!(f.runit_dir().join("run").exists());
    assert!(info.backend == Backend::Runit && info.enabled && info.active);
    let calls = f.calls();
    assert!(
        calls.len() == 1 && calls[0].0 == "sv" && calls[0].1.contains(&"start".to_owned()),
        "{calls:?}"
    );
}

// go: internal/service/service_backends_init_test.go::TestInstallRunitRootActivatesTheService
#[test]
fn go_install_runit_root_activates_the_service() {
    let f = fx("linux", 0, &[], &[]);
    fs::create_dir_all(f.host.runit_system_link.parent().expect("parent")).expect("mkdir");
    let info = f.host.install_runit(EXE, &[]).expect("install");
    assert!(f.host.runit_system_dir.join("run").exists());
    assert_eq!(
        f.links.lock().expect("links").0,
        std::slice::from_ref(&f.host.runit_system_link)
    );
    assert!(
        f.host.runit_system_link.exists(),
        "activation symlink not created"
    );
    assert!(info.active);
    let calls = f.calls();
    assert!(
        calls.len() == 1 && calls[0].1.contains(&"busbar".to_owned()),
        "{calls:?}"
    );
}

// go: internal/service/service_backends_init_test.go::TestInstallRunitErrorPaths
#[test]
fn go_install_runit_error_paths() {
    let mut f = fx("linux", 1000, &[], &[]);
    f.run(|_, _| Err("boom".into()));
    let info = f.host.install_runit(EXE, &[]).expect("install");
    assert!(
        info.enabled && !info.active,
        "start failure leaves the service enabled but inactive"
    );

    let mut f = fx("linux", 1000, &[], &[]);
    f.host.home = None;
    assert!(f.host.install_runit(EXE, &[]).is_err());
}

// go: internal/service/service_backends_init_test.go::TestStatusRunit
#[test]
fn go_status_runit() {
    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.runit_dir().join("run"), "#!/bin/sh\n");
    f.run(|_, _| Ok("run: busbar: (pid 1) 0s".into()));
    assert!(f.host.status_runit().expect("status").active);

    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.runit_dir().join("run"), "#!/bin/sh\n");
    f.run(|_, _| Ok("down: busbar: 1s, normally up".into()));
    assert!(!f.host.status_runit().expect("present").active);

    assert!(
        fx("linux", 1000, &[], &[]).host.status_runit().is_none(),
        "no run script"
    );
    let mut f = fx("linux", 1000, &[], &[]);
    f.host.home = None;
    assert!(f.host.status_runit().is_none(), "missing home");
}

// go: internal/service/service_backends_init_test.go::TestUninstallRunit
#[test]
fn go_uninstall_runit() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.runit_dir().join("run"), "#!/bin/sh\n");
    assert!(f.host.uninstall_runit().is_some());
    assert!(!f.runit_dir().exists(), "service directory still present");
    let calls = f.calls();
    assert!(
        calls.len() == 1 && calls[0].1.contains(&"stop".to_owned()),
        "{calls:?}"
    );

    let f = fx("linux", 0, &[], &[]);
    write(&f.host.runit_system_dir.join("run"), "#!/bin/sh\n");
    fs::create_dir_all(f.host.runit_system_link.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&f.host.runit_system_dir, &f.host.runit_system_link).expect("link");
    assert!(f.host.uninstall_runit().is_some());
    assert!(
        f.links
            .lock()
            .expect("links")
            .1
            .contains(&f.host.runit_system_link)
    );
    assert!(
        !f.host.runit_system_link.exists(),
        "activation symlink still present"
    );

    assert!(
        fx("linux", 1000, &[], &[]).host.uninstall_runit().is_none(),
        "nothing installed"
    );
}

// go: internal/service/service_backends_init_test.go::TestControlRunit
#[test]
fn go_control_runit() {
    let f = fx("linux", 1000, &[], &[]);
    write(&f.runit_dir().join("run"), "#!/bin/sh\n");
    f.host.restart().expect("restart");
    let want = f.runit_dir().to_string_lossy().into_owned();
    let calls = f.calls();
    let last = calls.last().expect("a call");
    assert!(last.0 == "sv" && last.1.contains(&want), "{calls:?}");
}

// go: internal/service/service_backends_init_test.go::TestInitScriptsParseAsShell
#[test]
fn go_init_scripts_parse_as_shell() {
    let scripts = [
        (
            "openrc plain",
            render_openrc_script(EXE, &args(&["--rtk=true"])),
        ),
        (
            "openrc spaced",
            render_openrc_script("/opt/my apps/busbar", &args(&["--name=a b"])),
        ),
        ("runit plain", render_runit_run(EXE, &args(&["--rtk=true"]))),
        (
            "runit spaced",
            render_runit_run("/opt/my apps/busbar", &args(&["--name=a b"])),
        ),
    ];
    for (name, script) in scripts {
        let path = tempfile::NamedTempFile::new().expect("script file");
        fs::write(path.path(), &script).expect("write");
        let out = Command::new("sh")
            .arg("-n")
            .arg(path.path())
            .output()
            .expect("sh -n");
        assert!(
            out.status.success(),
            "{name}: {}\n---\n{script}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

// ---- windows task ---------------------------------------------------------

fn arg_after<'a>(a: &'a [String], flag: &str) -> &'a str {
    a.iter()
        .position(|x| x == flag)
        .and_then(|i| a.get(i + 1))
        .map_or("", String::as_str)
}

// go: internal/service/service_backends_task_test.go::TestWindowsTaskGuardsOffWindows
#[test]
fn go_windows_task_guards_off_windows() {
    let f = fx("linux", 1000, &[], &[]);
    assert!(
        f.host
            .install_windows_task("C:\\busbar.exe", &[])
            .is_err()
    );
    assert!(f.host.uninstall_windows_task().is_none());
    assert!(f.host.status_windows_task().is_none());
}

// go: internal/service/service_backends_task_test.go::TestInstallWindowsTaskOnWindows
#[test]
fn go_install_windows_task_on_windows() {
    let f = fx("windows", 1000, &[], &[]);
    let info = f
        .host
        .install_windows_task(r"C:\busbar.exe", &args(&["--rtk=true"]))
        .expect("install");
    assert!(
        info.backend == Backend::WindowsTask && info.enabled && info.active,
        "{info:?}"
    );
    assert_eq!(info.path, SERVICE_NAME);
    let calls = f.calls();
    let create = calls
        .iter()
        .find(|(n, a)| n == "schtasks.exe" && a.contains(&"/create".to_owned()))
        .expect("/create");
    let a = &create.1;
    assert!(
        !a.contains(&"SYSTEM".to_owned()),
        "must not run as SYSTEM: {a:?}"
    );
    assert!(a.contains(&"onlogon".to_owned()), "{a:?}");
    assert!(
        a.contains(&"/it".to_owned()),
        "interactive-only, no stored password: {a:?}"
    );
    assert!(!a.contains(&"/rp".to_owned()), "{a:?}");
    assert!(
        a.contains(&"/ru".to_owned()) && a.contains(&"bima".to_owned()),
        "{a:?}"
    );
    assert!(!a.contains(&"/rl".to_owned()), "{a:?}");
    assert_eq!(arg_after(a, "/tr"), r"C:\busbar.exe --rtk=true serve");

    let f = fx("windows", 1000, &[], &[]);
    f.host
        .install_windows_task(r"C:\busbar.exe", &[])
        .expect("install");
    let calls = f.calls();
    let create = calls
        .iter()
        .find(|(_, a)| a.contains(&"/create".to_owned()))
        .expect("/create");
    assert_eq!(arg_after(&create.1, "/tr"), r"C:\busbar.exe serve");
}

// go: internal/service/service_backends_task_test.go::TestWindowsCommandLineQuotesForCmd
#[test]
fn go_windows_command_line_quotes_for_cmd() {
    let got = windows_command_line(
        r"C:\Program Files\busbar\busbar.exe",
        &args(&["--rtk=true"]),
    );
    assert_eq!(
        got,
        r#""C:\Program Files\busbar\busbar.exe" --rtk=true"#
    );
    assert!(
        !got.contains(r"\\"),
        "must not escape backslashes for cmd.exe"
    );
}

// go: internal/service/service_backends_task_test.go::TestInstallWindowsTaskErrorPaths
#[test]
fn go_install_windows_task_error_paths() {
    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, a| {
        if a.contains(&"/create") {
            Err("access denied".into())
        } else {
            Ok(String::new())
        }
    });
    assert!(
        f.host
            .install_windows_task(r"C:\busbar.exe", &[])
            .is_err()
    );

    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, a| {
        if a.contains(&"/run") {
            Err("boom".into())
        } else {
            Ok(String::new())
        }
    });
    let info = f
        .host
        .install_windows_task(r"C:\busbar.exe", &[])
        .expect("install");
    assert!(info.enabled && !info.active, "{info:?}");
}

// go: internal/service/service_backends_task_test.go::TestStatusWindowsTask
#[test]
fn go_status_windows_task() {
    // (state, probe error, ok, active, unknown)
    let cases: [(&str, Option<&str>, bool, bool, bool); 5] = [
        ("4", None, true, true, false),
        ("3", None, true, false, false),
        ("1", None, true, false, false),
        ("", Some("no task"), false, false, false),
        ("", None, true, false, true),
    ];
    for (state, err, want_ok, want_active, want_unknown) in cases {
        let mut f = fx("windows", 1000, &[], &[]);
        f.run(move |n, _| match err {
            Some(e) => Err(e.into()),
            None if n.contains("powershell") => Ok(state.into()),
            None => Ok(format!("{SERVICE_NAME}  Ready")),
        });
        let got = f.host.status_windows_task();
        assert_eq!(got.is_some(), want_ok, "state {state:?}");
        if let Some(info) = got {
            assert_eq!(
                (info.active, info.active_unknown),
                (want_active, want_unknown),
                "state {state:?}"
            );
        }
    }
}

// go: internal/service/service_backends_task_test.go::TestUninstallWindowsTask
#[test]
fn go_uninstall_windows_task() {
    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, a| {
        Ok(if a.contains(&"/query") {
            format!("{SERVICE_NAME}  Ready")
        } else {
            String::new()
        })
    });
    assert!(f.host.uninstall_windows_task().is_some());
    assert!(
        f.has_call("schtasks.exe", "/end") && f.has_call("schtasks.exe", "/delete"),
        "{:?}",
        f.calls()
    );

    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, _| Err("not found".into()));
    assert!(f.host.uninstall_windows_task().is_none());

    let mut f = fx("windows", 1000, &[], &[]);
    f.run(|_, _| Ok("some other task".into()));
    assert!(f.host.uninstall_windows_task().is_none());
}

// go: internal/service/service_backends_task_test.go::TestControlWindowsTask
#[test]
fn go_control_windows_task() {
    for (op, flags) in [
        ("start", &["/run"][..]),
        ("stop", &["/end"][..]),
        ("restart", &["/end", "/run"][..]),
    ] {
        let f = fx("windows", 1000, &[], &[]);
        f.host.control_windows_task(op).expect(op);
        for flag in flags {
            assert!(f.has_call("schtasks.exe", flag), "{op}: {:?}", f.calls());
        }
    }
    assert!(
        fx("windows", 1000, &[], &[])
            .host
            .control_windows_task("explode")
            .is_err()
    );
}

// ---- windows run ----------------------------------------------------------

const EXIT_DENIED: &str =
    "service: schtasks.exe /create /tn busbar /f: exit status 1: ERROR: Access is denied.";

// go: internal/service/service_backends_windows_run_test.go::TestWindowsRunGuardsOffWindows
#[test]
fn go_windows_run_guards_off_windows() {
    let f = fx("linux", 1000, &[], &[]);
    assert!(f.host.install_windows_run(EXE, &[]).is_err());
    assert!(f.host.uninstall_windows_run().is_none());
    assert!(f.host.status_windows_run().is_none());
}

// go: internal/service/service_backends_windows_run_test.go::TestInstallWindowsRun
#[test]
fn go_install_windows_run() {
    let mut f = fx("windows", 1000, &[], &[]);
    f.host.windows.is_elevated = Box::new(|| false);
    let info = f
        .host
        .install_windows_run(
            r"C:\Program Files\busbar\busbar.exe",
            &args(&["--rtk=true"]),
        )
        .expect("install");
    assert_eq!(info.backend, Backend::WindowsRun);
    assert!(info.enabled && !info.active);
    assert_eq!(
        info.path,
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\busbar"
    );
    let want = r#""C:\Program Files\busbar\busbar.exe" --rtk=true start"#;
    assert_eq!(info.exec, want);
    assert_eq!(f.run_entries.lock().expect("reg")[SERVICE_NAME], want);
    assert!(!want.contains(r"\\"));

    let mut f = fx("windows", 1000, &[], &[]);
    f.host.windows.write = Box::new(|_, _| Err("registry write blocked".into()));
    assert!(
        f.host
            .install_windows_run(r"C:\busbar.exe", &[])
            .is_err()
    );
}

// go: internal/service/service_backends_windows_run_test.go::TestStatusAndUninstallWindowsRun
#[test]
fn go_status_and_uninstall_windows_run() {
    let mut f = fx("windows", 1000, &[], &[]);
    assert!(
        f.host.status_windows_run().is_none(),
        "Run key has no entry"
    );
    f.run_entries.lock().expect("reg").insert(
        SERVICE_NAME.into(),
        r#""C:\busbar.exe" start"#.into(),
    );
    let info = f.host.status_windows_run().expect("status");
    assert!(info.backend == Backend::WindowsRun && info.enabled);
    f.host.windows.read = Box::new(|_| Err("boom".into()));
    assert!(f.host.status_windows_run().is_none(), "read error");

    let f = fx("windows", 1000, &[], &[]);
    f.run_entries.lock().expect("reg").insert(
        SERVICE_NAME.into(),
        r#""C:\busbar.exe" start"#.into(),
    );
    let info = f.host.uninstall_windows_run().expect("uninstall");
    assert_eq!(info.backend, Backend::WindowsRun);
    assert!(f.run_entries.lock().expect("reg").is_empty());
    assert!(f.host.uninstall_windows_run().is_none(), "second uninstall");
    let mut f = fx("windows", 1000, &[], &[]);
    f.host.windows.delete = Box::new(|_| Err("boom".into()));
    assert!(f.host.uninstall_windows_run().is_none(), "delete error");
}

fn windows_install_fx(elevated: bool) -> Fx {
    let mut f = fx("windows", 1000, &["schtasks.exe"], &[]);
    f.host.windows.is_elevated = Box::new(move || elevated);
    f
}

// go: internal/service/service_backends_windows_run_test.go::TestInstallWindowsFallback
#[test]
fn go_install_windows_fallback() {
    // An unelevated session skips schtasks and installs windows-run.
    let f = windows_install_fx(false);
    let info = f
        .host
        .install(Path::new(r"C:\busbar.exe"), &args(&["--rtk=true"]))
        .expect("install");
    assert!(info.backend == Backend::WindowsRun && info.enabled);
    assert!(
        f.calls().iter().all(|(n, _)| n != "schtasks.exe"),
        "{:?}",
        f.calls()
    );
    assert!(
        !f.run_entries
            .lock()
            .expect("reg")
            .get(SERVICE_NAME)
            .is_none_or(String::is_empty)
    );

    // Falls back to windows-run when schtasks fails with an exit error.
    let mut f = windows_install_fx(true);
    f.run(|_, a| {
        if a.contains(&"/create") {
            Err(EXIT_DENIED.into())
        } else {
            Ok(String::new())
        }
    });
    let info = f
        .host
        .install(Path::new(r"C:\busbar.exe"), &[])
        .expect("install");
    assert_eq!(info.backend, Backend::WindowsRun);
    assert!(
        f.run_entries
            .lock()
            .expect("reg")
            .contains_key(SERVICE_NAME)
    );

    // Both fail: the raw schtasks diagnostic and the fallback failure are preserved.
    let mut f = windows_install_fx(true);
    f.host.windows.write = Box::new(|_, _| Err("hkcu denied".into()));
    f.run(|_, a| {
        if a.contains(&"/create") {
            Err(EXIT_DENIED.into())
        } else {
            Ok(String::new())
        }
    });
    let err = f
        .host
        .install(Path::new(r"C:\busbar.exe"), &[])
        .expect_err("both fail")
        .to_string();
    assert!(
        err.contains("ERROR: Access is denied.") && err.contains("hkcu denied"),
        "{err}"
    );

    // A forced windows-task override does not fall back silently.
    let mut f = windows_install_fx(false);
    f.set_env(BACKEND_OVERRIDE_ENV, "windows-task");
    f.run(|_, a| {
        if a.contains(&"/create") {
            Err(EXIT_DENIED.into())
        } else {
            Ok(String::new())
        }
    });
    assert!(
        f.host
            .install(Path::new(r"C:\busbar.exe"), &[])
            .is_err()
    );
    assert!(
        f.run_entries.lock().expect("reg").is_empty(),
        "forced windows-task must not write a Run entry"
    );

    // A forced windows-run override installs windows-run even when elevated.
    let f = windows_install_fx(true);
    f.set_env(BACKEND_OVERRIDE_ENV, "windows-run");
    let info = f
        .host
        .install(Path::new(r"C:\busbar.exe"), &[])
        .expect("install");
    assert_eq!(info.backend, Backend::WindowsRun);
    assert!(f.calls().is_empty(), "{:?}", f.calls());
}

// go: internal/service/service_backends_windows_run_test.go::TestDetectStatusUninstallAndControlWindowsRun
#[test]
fn go_detect_status_uninstall_and_control_windows_run() {
    let f = fx("linux", 1000, &[], &[]);
    f.set_env(BACKEND_OVERRIDE_ENV, "windows-run");
    assert_eq!(f.host.detect(), Backend::WindowsRun);
    f.set_env(BACKEND_OVERRIDE_ENV, "windows-task");
    assert_eq!(f.host.detect(), Backend::WindowsTask);

    // Status prefers the scheduled task when present, else reports windows-run.
    let mut f = fx("windows", 1000, &[], &[]);
    f.run_entries.lock().expect("reg").insert(
        SERVICE_NAME.into(),
        r#""C:\busbar.exe" start"#.into(),
    );
    f.run(|_, _| Err("task not found".into()));
    assert_eq!(
        f.host.status().map(|i| i.backend),
        Some(Backend::WindowsRun)
    );
    f.run(|n, a| {
        if a.contains(&"/query") {
            Ok(format!("{SERVICE_NAME}  Ready"))
        } else if n.contains("powershell") {
            Ok("4".into())
        } else {
            Ok(String::new())
        }
    });
    assert_eq!(
        f.host.status().map(|i| i.backend),
        Some(Backend::WindowsTask)
    );

    // Uninstall removes windows-run alone, then task + Run when both exist.
    let mut f = fx("windows", 1000, &[], &[]);
    f.run_entries.lock().expect("reg").insert(
        SERVICE_NAME.into(),
        r#""C:\busbar.exe" start"#.into(),
    );
    f.run(|_, _| Err("no task".into()));
    let removed = f.host.uninstall().expect("uninstall");
    assert_eq!(
        removed.iter().map(|i| i.backend).collect::<Vec<_>>(),
        [Backend::WindowsRun]
    );
    assert!(f.run_entries.lock().expect("reg").is_empty());
    f.run_entries.lock().expect("reg").insert(
        SERVICE_NAME.into(),
        r#""C:\busbar.exe" start"#.into(),
    );
    f.run(|_, a| {
        Ok(if a.contains(&"/query") {
            format!("{SERVICE_NAME}  Ready")
        } else {
            String::new()
        })
    });
    let removed = f.host.uninstall().expect("uninstall both");
    assert_eq!(
        removed.iter().map(|i| i.backend).collect::<Vec<_>>(),
        [Backend::WindowsTask, Backend::WindowsRun]
    );

    // Start/Stop/Restart report there is no supervisor for windows-run.
    let mut f = fx("windows", 1000, &[], &[]);
    f.run_entries.lock().expect("reg").insert(
        SERVICE_NAME.into(),
        r#""C:\busbar.exe" start"#.into(),
    );
    f.run(|_, _| Err("no task".into()));
    for result in [f.host.start(), f.host.stop(), f.host.restart()] {
        assert!(
            matches!(result, Err(ServiceError::NoSupervisor)),
            "{result:?}"
        );
    }
}

// go: internal/service/service_backends_windows_run_test.go::TestWindowsRunStartupApprovedState
#[test]
fn go_windows_run_startup_approved_state() {
    let entry = r#""C:\busbar.exe" start"#;
    // Status reports Enabled false when StartupApproved disables the entry.
    let mut f = fx("windows", 1000, &[], &[]);
    f.run_entries
        .lock()
        .expect("reg")
        .insert(SERVICE_NAME.into(), entry.into());
    f.host.windows.approved = Box::new(|_| Ok(false));
    assert!(!f.host.status_windows_run().expect("status").enabled);

    // A StartupApproved read error fails open to enabled.
    f.host.windows.approved = Box::new(|_| Err("registry read error".into()));
    assert!(f.host.status_windows_run().expect("status").enabled);

    // Install clears a disabled override and restores Enabled.
    let mut f = fx("windows", 1000, &[], &[]);
    let approved = Arc::new(Mutex::new(false));
    let (a1, a2) = (approved.clone(), approved.clone());
    f.host.windows.approved = Box::new(move |_| Ok(*a1.lock().expect("flag")));
    f.host.windows.clear_approved = Box::new(move |_| {
        *a2.lock().expect("flag") = true;
        Ok(())
    });
    let info = f
        .host
        .install_windows_run(r"C:\busbar.exe", &[])
        .expect("install");
    assert!(info.enabled);
    assert!(
        f.host
            .status_windows_run()
            .expect("status after install")
            .enabled
    );

    // Uninstall clears the override when deleting the Run value.
    let mut f = fx("windows", 1000, &[], &[]);
    f.run_entries
        .lock()
        .expect("reg")
        .insert(SERVICE_NAME.into(), entry.into());
    let cleared = Arc::new(Mutex::new(0));
    let c = cleared.clone();
    f.host.windows.clear_approved = Box::new(move |_| {
        *c.lock().expect("count") += 1;
        Ok(())
    });
    assert!(f.host.uninstall_windows_run().is_some());
    assert_eq!(*cleared.lock().expect("count"), 1);
}

#[test]
fn every_backend_keeps_the_data_directory_and_port() {
    let backends: [(&str, &str); 6] = [
        ("linux", "systemd-user"),
        ("darwin", "launchd"),
        ("linux", "openrc"),
        ("linux", "runit"),
        ("linux", "cron"),
        ("windows", "windows-run"),
    ];
    for (goos, backend) in backends {
        let f = fx(goos, 0, &[], &[]);
        f.set_env(BACKEND_OVERRIDE_ENV, backend);
        let mut host = f.host;
        // The system-wide runit tree is a stub inside the fixture.
        host.symlink = Box::new(|_, _| Ok(()));
        if let Some(dir) = host.openrc_service_path.parent() {
            fs::create_dir_all(dir).expect("init.d");
        }
        let paths = busbar_server::daemon::Paths::new(Path::new("/data/my dir"));
        let mut out = Vec::new();
        busbar_server::cmd::service_install(&mut out, &host, Path::new(EXE), &paths, 3000, &args(&["--port=1"]))
            .unwrap_or_else(|e| panic!("{backend}: {e}"));
        let entry = match backend {
            "systemd-user" => fs::read_to_string(host.user_unit_path().expect("unit")).expect("unit"),
            "launchd" => fs::read_to_string(host.launchd_plist_path().expect("plist")).expect("plist"),
            "openrc" => fs::read_to_string(&host.openrc_service_path).unwrap_or_else(|e| panic!("openrc: {e}")),
            "runit" => fs::read_to_string(host.runit_service_dir().expect("dir").join("run")).expect("run"),
            "cron" => (host.read_crontab)(),
            _ => (host.windows.read)(SERVICE_NAME).expect("registry").expect("entry"),
        };
        assert!(entry.contains("--port=3000") && !entry.contains("--port=1"), "{backend}: {entry}");
        let want = if backend == "launchd" {
            "<string>--data-dir=/data/my dir</string>"
        } else if matches!(backend, "openrc" | "runit" | "cron") {
            "'--data-dir=/data/my dir'"
        } else {
            "\"--data-dir=/data/my dir\""
        };
        assert!(entry.contains(want), "{backend}: {entry}");
    }
}

#[test]
fn restart_and_status_use_the_service_that_runs_the_gateway() {
    let mut f = fx("linux", 1000, &[], &[]);
    write(&f.home.join(".config/systemd/user").join(UNIT_NAME), "[Service]\n");
    f.run(|_, _| Ok(String::new()));
    let data = tempfile::tempdir().expect("data dir");
    let paths = busbar_server::daemon::Paths::new(data.path());
    let mut out = Vec::new();
    for verb in ["status", "restart"] {
        let handled = busbar_server::cmd::control_service(&mut out, &f.host, &paths, "http://127.0.0.1:1", verb);
        assert!(handled.expect(verb), "{verb}");
    }
    let calls = f.calls();
    assert!(
        calls.iter().any(|(name, a)| name == "systemctl" && a.iter().any(|a| a == "restart")),
        "{calls:?}"
    );
}
