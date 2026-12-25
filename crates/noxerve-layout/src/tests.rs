//! Tests of the node's tree: the roots on each system, the store, a
//! worker's folders and the folders a service sees.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::guest::View;
use crate::{Class, Error, Mode, Os, Roots, join};

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn env(vars: &[(&'static str, &str)]) -> impl Fn(&'static str) -> Option<OsString> + use<> {
    let vars: HashMap<&'static str, OsString> =
        vars.iter().map(|(k, v)| (*k, OsString::from(v))).collect();
    move |name| vars.get(name).cloned()
}

fn roots(os: Os, mode: Mode, vars: &[(&'static str, &str)]) -> Roots {
    Roots::of(os, mode, env(vars)).unwrap()
}

fn path(parts: &[&str]) -> PathBuf {
    join(Path::new(parts[0]), &parts[1..])
}

#[test]
fn linux_systems_take_systemds_folders_first() {
    let plain = roots(Os::Linux, Mode::System, &[]);
    assert_eq!(plain.config, Path::new("/etc/noxerve"));
    assert_eq!(plain.state, Path::new("/var/lib/noxerve"));
    assert_eq!(plain.cache, Path::new("/var/cache/noxerve"));
    assert_eq!(plain.logs, Path::new("/var/log/noxerve"));
    assert_eq!(plain.run, Path::new("/run/noxerve"));

    let unit = roots(
        Os::Linux,
        Mode::System,
        &[
            ("STATE_DIRECTORY", "/srv/state:/srv/other"),
            ("CACHE_DIRECTORY", "relative/is/ignored"),
        ],
    );
    assert_eq!(unit.state, Path::new("/srv/state"));
    assert_eq!(unit.cache, plain.cache);
}

#[test]
fn linux_users_follow_xdg() {
    let home = [("HOME", "/home/u")];
    let user = roots(Os::Linux, Mode::User, &home);
    assert_eq!(user.config, Path::new("/home/u/.config/noxerve"));
    assert_eq!(user.state, Path::new("/home/u/.local/share/noxerve"));
    assert_eq!(user.cache, Path::new("/home/u/.cache/noxerve"));
    assert_eq!(user.logs, Path::new("/home/u/.local/state/noxerve/logs"));
    assert_eq!(user.run, Path::new("/home/u/.local/state/noxerve/run"));

    let xdg = roots(
        Os::Linux,
        Mode::User,
        &[
            ("XDG_DATA_HOME", "/d"),
            ("XDG_CONFIG_HOME", "/c"),
            ("XDG_CACHE_HOME", "/k"),
            ("XDG_STATE_HOME", "/s"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ],
    );
    assert_eq!(xdg.state, Path::new("/d/noxerve"));
    assert_eq!(xdg.config, Path::new("/c/noxerve"));
    assert_eq!(xdg.cache, Path::new("/k/noxerve"));
    assert_eq!(xdg.logs, Path::new("/s/noxerve/logs"));
    assert_eq!(xdg.run, Path::new("/run/user/1000/noxerve"));

    assert_eq!(
        Roots::of(Os::Linux, Mode::User, env(&[])),
        Err(Error::Missing("HOME"))
    );
}

#[test]
fn mac_os_uses_its_library_folders() {
    let system = roots(Os::MacOs, Mode::System, &[]);
    let support = path(&["/Library", "Application Support", "org.noxerve"]);
    assert_eq!(system.config, support.join("config"));
    assert_eq!(system.state, support.join("state"));
    assert_eq!(system.cache, path(&["/Library", "Caches", "org.noxerve"]));
    assert_eq!(system.logs, path(&["/Library", "Logs", "org.noxerve"]));
    assert_eq!(system.run, Path::new("/var/run/org.noxerve"));

    let user = roots(
        Os::MacOs,
        Mode::User,
        &[("HOME", "/Users/u"), ("TMPDIR", "/private/t")],
    );
    let support = path(&["/Users/u", "Library", "Application Support", "org.noxerve"]);
    assert_eq!(user.state, support.join("state"));
    assert_eq!(
        user.cache,
        path(&["/Users/u", "Library", "Caches", "org.noxerve"])
    );
    assert_eq!(user.run, path(&["/private/t", "org.noxerve"]));
}

#[test]
fn windows_uses_program_data_or_local_app_data() {
    let system = roots(Os::Windows, Mode::System, &[]);
    let base = path(&[r"C:\ProgramData", "NoXerve"]);
    for class in Class::ALL {
        assert_eq!(system.get(class), base.join(class.name()));
    }
    let user = roots(
        Os::Windows,
        Mode::User,
        &[("LOCALAPPDATA", r"C:\Users\u\AppData\Local")],
    );
    assert_eq!(
        user.state,
        path(&[r"C:\Users\u\AppData\Local", "NoXerve", "state"])
    );
    assert_eq!(
        Roots::of(Os::Windows, Mode::User, env(&[])),
        Err(Error::Missing("LOCALAPPDATA"))
    );
}

#[test]
fn one_root_holds_the_five_classes_and_one_may_move() {
    let roots = Roots::under("/srv/noxerve").with(Class::Cache, "/mnt/fast");
    assert_eq!(roots.get(Class::Config), Path::new("/srv/noxerve/config"));
    assert_eq!(roots.get(Class::Run), Path::new("/srv/noxerve/run"));
    assert_eq!(roots.get(Class::Cache), Path::new("/mnt/fast"));
}

#[test]
fn the_store_keeps_each_package_once_by_digest() {
    let roots = Roots::under("/n");
    let store = roots.store();
    let dir = path(&["/n", "state", "store", "blake3", DIGEST]);
    assert_eq!(store.package_dir(DIGEST).unwrap(), dir);
    assert_eq!(store.package(DIGEST).unwrap(), dir.join("package"));
    assert_eq!(store.signature(DIGEST).unwrap(), dir.join("package.sig"));
    assert_eq!(
        store.assets(DIGEST).unwrap(),
        path(&[dir.to_str().unwrap(), "files", "assets"])
    );
    assert_eq!(
        store.revocation_list(7),
        path(&["/n", "state", "store", "revocations", "7"])
    );
    for bad in ["", "../x", &*DIGEST.to_uppercase(), &DIGEST[1..]] {
        assert!(store.package(bad).is_err(), "{bad}");
    }

    let platform = roots.platform();
    assert_eq!(
        platform.current(),
        path(&["/n", "state", "platform", "current"])
    );
    assert_eq!(
        platform.generation(3),
        path(&["/n", "state", "platform", "generations", "3"])
    );
    assert_eq!(roots.format(), path(&["/n", "state", "FORMAT"]));
    assert_eq!(roots.node_id(), path(&["/n", "state", "node", "id"]));
    assert_eq!(
        roots.compiled("1f2e", DIGEST).unwrap(),
        path(&[
            "/n",
            "cache",
            "compiled",
            "1f2e",
            format!("{DIGEST}.cwasm").as_str()
        ])
    );
    assert_eq!(
        roots.fetch(DIGEST).unwrap(),
        path(&["/n", "cache", "fetch", format!("{DIGEST}.part").as_str()])
    );
}

#[test]
fn a_worker_has_one_folder_in_each_class() {
    let roots = Roots::under("/n");
    let w = roots.worker("org.example.shop", "42").unwrap();
    let state = path(&["/n", "state", "services", "org.example.shop", "42"]);
    assert_eq!(w.dir(), state);
    assert_eq!(w.key(), path(&[state.to_str().unwrap(), "key", "peer"]));
    assert_eq!(
        w.origin(),
        path(&[state.to_str().unwrap(), "replicated", "ORIGIN"])
    );
    let cache = path(&["/n", "cache", "services", "org.example.shop", "42"]);
    assert_eq!(w.cache(), cache.join("cache"));
    assert_eq!(w.tmp(), cache.join("tmp"));
    assert_eq!(
        w.log(),
        path(&["/n", "logs", "services", "org.example.shop", "42.log"])
    );
    assert_eq!(
        w.crash(3),
        path(&["/n", "logs", "crash", "org.example.shop", "42", "3.txt"])
    );
    assert_eq!(
        w.lock(),
        path(&["/n", "run", "services", "org.example.shop", "42", "lock"])
    );

    for (service, worker) in [("..", "1"), ("a/b", "1"), ("a", ""), ("a", "x y")] {
        assert!(roots.worker(service, worker).is_err(), "{service} {worker}");
    }
}

#[test]
fn each_folder_a_service_sees_has_one_backing_folder() {
    let roots = Roots::under("/n");
    let store = roots.store();
    let w = roots.worker("s", "1").unwrap();
    let spaces = path(&["/n", "state", "services", "s", "1", "spaces"]);
    let cases = [
        (View::Data, "/data", spaces.join("data")),
        (View::Cache, "/cache", w.cache()),
        (View::Tmp, "/tmp", w.tmp()),
        (View::Assets, "/assets", store.assets(DIGEST).unwrap()),
        (
            View::Space("photos"),
            "/spaces/photos",
            spaces.join("photos"),
        ),
    ];
    for (view, seen, backing) in cases {
        assert_eq!(view.path().unwrap(), seen);
        assert_eq!(w.backing(view, &store, DIGEST).unwrap(), backing);
        assert!(backing.starts_with(roots.get(view.class())), "{seen}");
        assert_eq!(view.writable(), seen != "/assets");
    }
    for bad in ["data", "..", "a/b", ""] {
        assert!(View::Space(bad).path().is_err(), "{bad}");
        assert!(
            w.backing(View::Space(bad), &store, DIGEST).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_name_means_one_file_on_every_system() {
    let roots = Roots::under("/n");
    let refused = [
        // One folder with its lowercase name where case does not count.
        "Shop",
        "DATA",
        // Windows drops a final `.` or space.
        "a.",
        "a ",
        ".",
        // Windows devices, in any case and with any extension.
        "con",
        "prn",
        "aux",
        "nul",
        "nul.txt",
        "com1",
        "com9.tar.gz",
        "com0",
        "lpt0.txt",
        "lpt1",
        "lpt9.log",
    ];
    for bad in refused {
        assert!(
            matches!(roots.worker(bad, "1"), Err(Error::Name { .. })),
            "service id {bad:?}"
        );
        assert!(
            matches!(roots.worker("s", bad), Err(Error::Name { .. })),
            "worker id {bad:?}"
        );
        assert!(View::Space(bad).path().is_err(), "space {bad:?}");
    }
    for good in [
        "console",
        "com10",
        "com",
        "lpt0x",
        "nul_",
        "a.b",
        ".a",
        "org.example.shop",
    ] {
        assert!(roots.worker(good, "1").is_ok(), "{good}");
        assert!(View::Space(good).path().is_ok(), "{good}");
    }
    assert_eq!(
        View::Space("data").path(),
        Err(Error::Reserved("data".into()))
    );
    assert!(View::Space("Data").path().is_err());
}

#[test]
fn roots_from_the_environment_are_absolute() {
    assert_eq!(
        Roots::of(Os::MacOs, Mode::User, env(&[("HOME", "Users/u")])),
        Err(Error::Missing("HOME"))
    );
    let tmp = roots(
        Os::MacOs,
        Mode::User,
        &[("HOME", "/Users/u"), ("TMPDIR", "private/t")],
    );
    assert_eq!(tmp.run, path(&["/tmp", "org.noxerve"]));

    assert_eq!(
        Roots::of(
            Os::Windows,
            Mode::User,
            env(&[("LOCALAPPDATA", r"AppData\Local")])
        ),
        Err(Error::Missing("LOCALAPPDATA"))
    );
    assert_eq!(
        Roots::of(Os::Windows, Mode::User, env(&[("LOCALAPPDATA", "C:")])),
        Err(Error::Missing("LOCALAPPDATA"))
    );
    let relative = roots(Os::Windows, Mode::System, &[("ProgramData", "ProgramData")]);
    assert_eq!(
        relative.state,
        path(&[r"C:\ProgramData", "NoXerve", "state"])
    );
    for root in [r"D:\Data", "D:/Data", r"\\server\share"] {
        let given = roots(Os::Windows, Mode::System, &[("ProgramData", root)]);
        assert_eq!(given.state, path(&[root, "NoXerve", "state"]), "{root}");
    }
}

#[test]
fn every_control_socket_fits_a_unix_socket() {
    // The longest ids a worker may have, under the longest run root of
    // each system's own convention: macOS gives each user a $TMPDIR of
    // this length, Linux uids have at most 10 digits, Windows user names
    // at most 20 characters.
    let long = "s".repeat(255);
    let long_worker = "w".repeat(crate::WORKER_ID_MAX);
    let cases = [
        roots(Os::Linux, Mode::System, &[]),
        roots(
            Os::Linux,
            Mode::User,
            &[
                ("HOME", "/home/u"),
                ("XDG_RUNTIME_DIR", "/run/user/4294967294"),
            ],
        ),
        roots(Os::MacOs, Mode::System, &[]),
        roots(
            Os::MacOs,
            Mode::User,
            &[
                ("HOME", "/Users/u"),
                (
                    "TMPDIR",
                    "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/",
                ),
            ],
        ),
        roots(Os::Windows, Mode::System, &[]),
        roots(
            Os::Windows,
            Mode::User,
            &[(
                "LOCALAPPDATA",
                r"C:\Users\abcdefghijklmnopqrst\AppData\Local",
            )],
        ),
    ];
    for roots in cases {
        let w = roots.worker(&long, &long_worker).unwrap();
        let control = w.control().unwrap();
        assert!(
            control.as_os_str().len() <= crate::SOCKET_MAX,
            "{control:?}"
        );
        assert!(control.starts_with(&roots.run), "{control:?}");
        let name = control.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 24, "{name}");
        assert!(name.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
    }

    let roots = Roots::under("/n");
    let w = roots.worker("s", &long_worker).unwrap();
    assert_eq!(w.log().file_name().unwrap().len(), 255);
    assert!(matches!(
        roots.worker("s", &"w".repeat(crate::WORKER_ID_MAX + 1)),
        Err(Error::Name { .. })
    ));
    let a = roots.worker("a", "1").unwrap();
    assert_eq!(
        a.control().unwrap().parent(),
        Some(&*path(&["/n", "run", "control"]))
    );
    for (service, worker) in [("a", "2"), ("b", "1"), ("a1", ""), ("a", "11")] {
        if let Ok(other) = roots.worker(service, worker) {
            assert_ne!(a.control(), other.control(), "{service} {worker}");
        }
    }

    let deep = Roots::under(format!("/{}", "d".repeat(80)));
    assert!(matches!(
        deep.worker("a", "1").unwrap().control(),
        Err(Error::Socket(len)) if len > crate::SOCKET_MAX
    ));
}
