// Copyright © The Daybrite Project
// SPDX-License-Identifier: MPL-2.0

//! The iOS Simulator tools of this host: Xcode's on a Mac, x86Sim's on Linux.
//!
//! x86Sim (<https://github.com/x86sim/x86sim>) runs Apple's own arm64 simulator runtimes on
//! x86-64 Linux and installs a toolchain that stands in for Xcode's. It is what makes
//! `ios-uikit` an experimental target there (DESIGN.md §17.4). Two halves live here:
//!
//!   * [`Driver`] builds the command for each thing `day` asks of a simulator. The callers keep
//!     their own timeouts and error handling, and a Mac runs the same `xcrun simctl` lines it
//!     always has.
//!   * [`Toolchain`] finds x86Sim's build tools and says what cargo and `cc` need to compile for
//!     the simulator without Xcode.
//!
//! Everything compiles on every host, and [`Driver::host`] picks at run time, so both mappings
//! are tested wherever the tests run.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What to do when x86Sim, or part of it, is missing.
pub(crate) const SETUP: &str = "ios-uikit on Linux is experimental and needs x86Sim \
     (https://github.com/x86sim/x86sim) with its app toolchain — `day doctor --toolkit uikit` \
     lists the steps";

/// What drives simulators on this host.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Driver {
    /// Xcode's `xcrun simctl`.
    Simctl,
    /// `x86sim`, which takes a device's UDID wherever it takes a name.
    X86Sim,
}

impl Driver {
    pub(crate) fn host() -> Self {
        if cfg!(target_os = "linux") {
            Self::X86Sim
        } else {
            Self::Simctl
        }
    }

    /// The tool's name, for messages.
    pub(crate) fn tool(self) -> &'static str {
        match self {
            Self::Simctl => "simctl",
            Self::X86Sim => "x86sim",
        }
    }

    /// `simctl list devices <filter>`, as text or JSON.
    ///
    /// x86Sim answers in simctl's format and lists every device whatever the filter, so a
    /// caller that wants booted ones reads each device's state.
    pub(crate) fn list(self, filter: &str, json: bool) -> Command {
        let mut cmd = match self {
            Self::Simctl => Command::new("xcrun"),
            Self::X86Sim => {
                let mut cmd = Command::new(x86sim_bin());
                cmd.args(["tool", "xcrun"]);
                cmd
            }
        };
        cmd.args(["simctl", "list", "devices", filter]);
        if json {
            cmd.arg("--json");
        }
        cmd
    }

    pub(crate) fn install(self, udid: &str, app: &Path) -> Command {
        let mut cmd = self.on(udid, &["install"]);
        cmd.arg(app);
        cmd
    }

    /// Start `bundle_id`. Both tools hand the app every `SIMCTL_CHILD_<NAME>` variable of the
    /// command's environment as `<NAME>`. `console` keeps the app's stdout and stderr on the
    /// command's own separate streams (not `--console-pty`), so they can be told apart.
    pub(crate) fn launch(self, udid: &str, bundle_id: &str, console: bool) -> Command {
        let console = if console { Some("--console") } else { None };
        match self {
            Self::Simctl => {
                let mut cmd = simctl(&["launch"]);
                cmd.args(console).args([udid, bundle_id]);
                cmd
            }
            Self::X86Sim => {
                let mut cmd = self.on(udid, &["launch"]);
                cmd.args(console).arg(bundle_id);
                cmd
            }
        }
    }

    pub(crate) fn terminate(self, udid: &str, bundle_id: &str) -> Command {
        let mut cmd = self.on_app(udid, "terminate", bundle_id, &[]);
        if self == Self::X86Sim {
            // Seven lines of error when the app was not running, the usual case before a launch.
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        cmd
    }

    /// Set `bundle_id`'s consent record for a `simctl privacy` service.
    pub(crate) fn grant(self, udid: &str, service: &str, bundle_id: &str) -> Command {
        match self {
            Self::Simctl => simctl(&["privacy", udid, "grant", service, bundle_id]),
            Self::X86Sim => self.on(udid, &["privacy", "grant", service, bundle_id]),
        }
    }

    /// Print the path of `bundle_id`'s data container on this host.
    pub(crate) fn data_container(self, udid: &str, bundle_id: &str) -> Command {
        self.on_app(udid, "get_app_container", bundle_id, &["data"])
    }

    /// Capture the screen to `path` as a PNG. `display` picks one of a two-display simulator's.
    ///
    /// x86Sim's `io screenshot` returns the framebuffer, sideways on a turned device; its
    /// `--scale 1` capture has the same pixels upright, which is what simctl returns.
    pub(crate) fn screenshot(self, udid: &str, display: Option<&str>, path: &Path) -> Command {
        match self {
            Self::Simctl => {
                let mut cmd = simctl(&["io", udid, "screenshot", "--type=png"]);
                cmd.args(display.map(|display| format!("--display={display}")));
                cmd.arg(path);
                cmd
            }
            Self::X86Sim => {
                let mut cmd = self.on(udid, &["screenshot"]);
                cmd.arg(path).args(["--scale", "1"]);
                cmd
            }
        }
    }

    /// Wait for the screen to stop moving before a capture, where that is needed. x86Sim draws
    /// a transition on the CPU, seconds behind the app that has already settled, and a capture
    /// taken then shows the page before. It gives up after three seconds, for a page that never
    /// stands still.
    pub(crate) fn settle(self, udid: &str) -> Option<Command> {
        match self {
            Self::Simctl => None,
            Self::X86Sim => Some(self.on(udid, &["wait", "still", "3"])),
        }
    }

    /// Record the screen to `path` until interrupted.
    ///
    /// Both write a line on stderr once the first frame is in ([`Self::recording`]). H.264 on
    /// Linux: x86Sim encodes on the CPU the simulator runs on, and HEVC took all of it.
    pub(crate) fn record(self, udid: &str, path: &Path) -> Command {
        let mut cmd = match self {
            Self::Simctl => simctl(&[
                "io",
                udid,
                "recordVideo",
                "--codec=hevc",
                "--mask=black",
                "--force",
            ]),
            Self::X86Sim => self.on(udid, &["io", "recordVideo", "--codec", "h264"]),
        };
        cmd.arg(path);
        cmd
    }

    /// Whether `line` is the recorder saying that it has started.
    pub(crate) fn recording(self, line: &str) -> bool {
        line.contains(match self {
            Self::Simctl => "Recording started",
            Self::X86Sim => "x86sim: recording",
        })
    }

    pub(crate) fn boot(self, udid: &str) -> Command {
        match self {
            Self::Simctl => simctl(&["boot", udid]),
            Self::X86Sim => {
                let mut cmd = Command::new(x86sim_bin());
                // `--wait`: x86Sim refuses a boot while the host is short of memory or busy.
                cmd.args(["start", udid, "--wait", "120"]);
                cmd
            }
        }
    }

    /// Wait until a booting simulator can take a launch.
    pub(crate) fn wait_booted(self, udid: &str) -> Command {
        match self {
            Self::Simctl => simctl(&["bootstatus", udid, "-b"]),
            Self::X86Sim => {
                let mut cmd = self.on(udid, &["wait", "home", "600"]);
                // It reports the home screen's brightness, as JSON.
                cmd.stdout(Stdio::null());
                cmd
            }
        }
    }

    pub(crate) fn shutdown(self, udid: &str) -> Command {
        match self {
            Self::Simctl => simctl(&["shutdown", udid]),
            Self::X86Sim => {
                let mut cmd = Command::new(x86sim_bin());
                cmd.args(["stop", udid]);
                cmd
            }
        }
    }

    /// `verb` on an app: simctl takes the device after the verb, x86Sim before it.
    fn on_app(self, udid: &str, verb: &str, bundle_id: &str, rest: &[&str]) -> Command {
        let mut cmd = self.on(udid, &[verb]);
        cmd.arg(bundle_id).args(rest);
        cmd
    }

    /// `simctl <verb> <udid> …` or `x86sim --phone <udid> <verb> …`.
    fn on(self, udid: &str, args: &[&str]) -> Command {
        match self {
            Self::Simctl => {
                let mut cmd = simctl(&args[..1]);
                cmd.arg(udid).args(&args[1..]);
                cmd
            }
            Self::X86Sim => {
                let mut cmd = Command::new(x86sim_bin());
                cmd.args(["--phone", udid]).args(args);
                cmd
            }
        }
    }
}

fn simctl(args: &[&str]) -> Command {
    let mut cmd = Command::new("xcrun");
    cmd.arg("simctl").args(args);
    cmd
}

/// x86Sim's `orientation`: print the device's, after turning it to `to` when one is given. The
/// names are devicectl's (`portrait`, `landscapeLeft`, …).
pub(crate) fn x86sim_orientation(udid: &str, to: Option<&str>) -> Command {
    let mut cmd = Driver::X86Sim.on(udid, &["orientation"]);
    cmd.args(to);
    cmd
}

/// `x86sim` as a program to run: the one on `PATH`, else the one its installer puts in
/// `~/.local/bin`, which a non-login shell often leaves off `PATH`.
fn x86sim_bin() -> OsString {
    find_x86sim().map_or_else(|| "x86sim".into(), PathBuf::into_os_string)
}

/// The installed `x86sim`, if there is one.
pub(crate) fn find_x86sim() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&on_path)
        .chain(home().map(|home| home.join(".local/bin")))
        .map(|dir| dir.join("x86sim"))
        .find(|bin| bin.is_file())
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The app toolchain x86Sim installs (`x86sim dev setup`): Swift, and Linux programs that answer
/// to the names of Xcode's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Toolchain {
    /// `xcodebuild`, `xcrun`, `libtool`, …
    bin: PathBuf,
    /// The C compiler and linker wrappers for Rust's iOS triples.
    rust: PathBuf,
    /// Swift's `clang` and `llvm-ar`.
    swift: PathBuf,
}

impl Toolchain {
    /// The toolchain on this host: `X86SIM_DEV_HOME`, else where x86Sim installs it.
    pub(crate) fn find() -> Option<Self> {
        let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        let root = set("X86SIM_DEV_HOME").map(PathBuf::from).or_else(|| {
            set("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| home().map(|home| home.join(".local/share")))
                .map(|data| data.join("x86sim-dev"))
        })?;
        Self::at(&root)
    }

    fn at(root: &Path) -> Option<Self> {
        let found = Self {
            bin: root.join("bin"),
            rust: root.join("shims/rust"),
            swift: root.join("swift/usr/bin"),
        };
        (found.bin.join("xcodebuild").is_file()
            && found.rust.join(cc_name("aarch64-apple-ios-sim")).is_file())
        .then_some(found)
    }

    /// The toolchain, or what to install.
    pub(crate) fn require() -> Result<Self, String> {
        Self::find().ok_or_else(|| SETUP.to_string())
    }

    /// The directories a build's `PATH` needs, in order.
    pub(crate) fn path(&self) -> [&Path; 3] {
        [&self.rust, &self.bin, &self.swift]
    }

    /// The iOS SDK for a Rust triple, device or simulator, which x86Sim takes from an Xcode
    /// download.
    pub(crate) fn sdk(&self, triple: &str) -> Option<PathBuf> {
        let out = Command::new(self.bin.join("xcrun"))
            .args(["--sdk", apple_platform(triple).0, "--show-sdk-path"])
            .output()
            .ok()?;
        let path = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        (out.status.success() && path.is_dir()).then_some(path)
    }

    /// What cargo, `cc` and bindgen need to compile for `triple`, which on a Mac they get from
    /// `xcrun`: the recipe of x86Sim's own Rust builds.
    pub(crate) fn cargo_env(&self, triple: &str, sdk: &Path) -> Vec<(String, OsString)> {
        let key = triple.replace('-', "_");
        let cc = self.rust.join(cc_name(triple)).into_os_string();
        let sysroot = format!("-isysroot {}", sdk.display());
        let linker = format!("CARGO_TARGET_{}_LINKER", key.to_uppercase());
        vec![
            (linker, cc.clone()),
            (format!("CC_{key}"), cc.clone()),
            (format!("CXX_{key}"), cc),
            (format!("AR_{key}"), self.swift.join("llvm-ar").into()),
            (format!("CFLAGS_{key}"), sysroot.clone().into()),
            (format!("CXXFLAGS_{key}"), sysroot.clone().into()),
            (
                format!("BINDGEN_EXTRA_CLANG_ARGS_{key}"),
                format!("--target={} {sysroot}", apple_platform(triple).1).into(),
            ),
        ]
    }

    /// One of the toolchain's LLVM programs, which edit Mach-O files where Apple's do on a Mac.
    pub(crate) fn llvm(&self, tool: &str) -> Command {
        Command::new(self.swift.join(format!("llvm-{tool}")))
    }

    /// What builds for iOS here, in the place of a Mac's `xcodebuild -version`: the Xcode whose
    /// SDK it is, named as x86Sim's so that a package never claims it came from Xcode.
    pub(crate) fn version(&self) -> Option<String> {
        let sdk = first_line(self.xcodebuild().arg("-version"))?;
        let x86sim = first_line(Command::new(x86sim_bin()).arg("version"))?;
        Some(format!("{x86sim} with the SDK of {sdk}"))
    }

    /// The clang that compiles for iOS here: Swift's, whichever one is on `PATH`.
    pub(crate) fn clang_version(&self) -> Option<String> {
        first_line(Command::new(self.swift.join("clang")).arg("--version"))
    }

    /// `xcodebuild`, with the toolchain's programs first on its `PATH`.
    fn xcodebuild(&self) -> Command {
        let mut cmd = Command::new(self.bin.join("xcodebuild"));
        // It is written in Swift, whose dictionaries come out in another order in every process:
        // without this no two builds write the same Info.plist.
        cmd.env("SWIFT_DETERMINISTIC_HASHING", "1");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(self.bin.clone()).chain(std::env::split_paths(&path));
        if let Ok(path) = std::env::join_paths(dirs) {
            cmd.env("PATH", path);
        }
        cmd
    }
}

/// The first line a program prints when it succeeds.
fn first_line(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or_default().trim();
    (out.status.success() && !line.is_empty()).then(|| line.to_string())
}

/// The SDK Xcode builds a Rust iOS triple with, and clang's name for the triple.
fn apple_platform(triple: &str) -> (&'static str, &'static str) {
    if triple.ends_with("-sim") {
        ("iphonesimulator", "arm64-apple-ios-simulator")
    } else {
        ("iphoneos", "arm64-apple-ios")
    }
}

/// x86Sim's compiler and linker wrapper for a Rust triple.
fn cc_name(triple: &str) -> String {
    format!("{triple}-cc")
}

/// `xcodebuild`, building the Runner of an iOS host project: Xcode's, or x86Sim's stand-in.
///
/// The stand-in accepts `-target` and drops it, then asks for a scheme ("No scheme specified").
/// Xcode is given the target, as it has always been: a checked-in project need not share a
/// scheme.
pub(crate) fn xcodebuild_runner() -> Result<(Command, [&'static str; 2]), String> {
    Ok(match Driver::host() {
        Driver::Simctl => (Command::new("xcodebuild"), ["-target", "Runner"]),
        Driver::X86Sim => (Toolchain::require()?.xcodebuild(), ["-scheme", "Runner"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "01AC658A-CD44-5965-A387-31F478CD920F";
    const APP: &str = "dev.example.app";

    /// A command's arguments, without the program (x86Sim's path depends on the machine).
    fn args(cmd: &Command) -> String {
        cmd.get_args()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn a_mac_runs_simctl() {
        let d = Driver::Simctl;
        let png = Path::new("s.png");
        assert_eq!(d.list("booted", false).get_program(), "xcrun");
        for (cmd, want) in [
            (d.list("booted", false), "simctl list devices booted"),
            (
                d.list("available", true),
                "simctl list devices available --json",
            ),
            (
                d.install(UDID, Path::new("A.app")),
                "simctl install UDID A.app",
            ),
            (
                d.launch(UDID, APP, true),
                "simctl launch --console UDID APP",
            ),
            (d.launch(UDID, APP, false), "simctl launch UDID APP"),
            (d.terminate("booted", APP), "simctl terminate booted APP"),
            (
                d.grant(UDID, "photos", APP),
                "simctl privacy UDID grant photos APP",
            ),
            (
                d.data_container("booted", APP),
                "simctl get_app_container booted APP data",
            ),
            (
                d.screenshot(UDID, None, png),
                "simctl io UDID screenshot --type=png s.png",
            ),
            (
                d.screenshot(UDID, Some("1"), png),
                "simctl io UDID screenshot --type=png --display=1 s.png",
            ),
            (
                d.record(UDID, Path::new("v.mp4")),
                "simctl io UDID recordVideo --codec=hevc --mask=black --force v.mp4",
            ),
            (d.boot(UDID), "simctl boot UDID"),
            (d.wait_booted(UDID), "simctl bootstatus UDID -b"),
            (d.shutdown(UDID), "simctl shutdown UDID"),
        ] {
            assert_eq!(args(&cmd), want.replace("UDID", UDID).replace("APP", APP));
        }
        assert!(d.settle(UDID).is_none());
        assert!(d.recording("Recording started"));
    }

    #[test]
    fn linux_runs_x86sim() {
        let d = Driver::X86Sim;
        for (cmd, want) in [
            (
                d.list("booted", false),
                "tool xcrun simctl list devices booted",
            ),
            (
                d.install(UDID, Path::new("A.app")),
                "--phone UDID install A.app",
            ),
            (
                d.launch(UDID, APP, true),
                "--phone UDID launch --console APP",
            ),
            (d.launch(UDID, APP, false), "--phone UDID launch APP"),
            (d.terminate(UDID, APP), "--phone UDID terminate APP"),
            (
                d.grant(UDID, "photos", APP),
                "--phone UDID privacy grant photos APP",
            ),
            (
                d.data_container(UDID, APP),
                "--phone UDID get_app_container APP data",
            ),
            (
                d.screenshot(UDID, None, Path::new("s.png")),
                "--phone UDID screenshot s.png --scale 1",
            ),
            (
                d.record(UDID, Path::new("v.mp4")),
                "--phone UDID io recordVideo --codec h264 v.mp4",
            ),
            (d.boot(UDID), "start UDID --wait 120"),
            (d.wait_booted(UDID), "--phone UDID wait home 600"),
            (d.shutdown(UDID), "stop UDID"),
            (d.settle(UDID).unwrap(), "--phone UDID wait still 3"),
            (
                x86sim_orientation(UDID, Some("landscapeLeft")),
                "--phone UDID orientation landscapeLeft",
            ),
            (x86sim_orientation(UDID, None), "--phone UDID orientation"),
        ] {
            assert_eq!(args(&cmd), want.replace("UDID", UDID).replace("APP", APP));
        }
        assert!(d.recording("x86sim: recording v.mp4 (Ctrl-C to stop)"));
        assert!(!d.recording("x265 [info]: HEVC encoder version 4.1"));
    }

    #[test]
    fn the_toolchain_is_found_whole_and_names_its_tools_for_cargo() {
        let root = std::env::temp_dir().join(format!("day-x86sim-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("shims/rust")).unwrap();
        std::fs::write(root.join("bin/xcodebuild"), []).unwrap();
        assert_eq!(Toolchain::at(&root), None, "no compiler wrapper yet");
        std::fs::write(root.join("shims/rust/aarch64-apple-ios-sim-cc"), []).unwrap();
        let tools = Toolchain::at(&root).expect("both halves are there");

        let env = tools.cargo_env("aarch64-apple-ios-sim", Path::new("/sdk"));
        let get = |k: &str| {
            let found = env.iter().find(|(name, _)| name == k);
            found.map(|(_, v)| v.to_string_lossy().into_owned())
        };
        let cc = root.join("shims/rust/aarch64-apple-ios-sim-cc");
        let cc = Some(cc.to_string_lossy().into_owned());
        assert_eq!(get("CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER"), cc);
        assert_eq!(get("CC_aarch64_apple_ios_sim"), cc);
        assert_eq!(
            get("CFLAGS_aarch64_apple_ios_sim").as_deref(),
            Some("-isysroot /sdk")
        );
        assert_eq!(tools.path()[0], root.join("shims/rust"));

        // `day pack` builds for devices, with the other SDK.
        assert_eq!(
            get("BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_ios_sim").as_deref(),
            Some("--target=arm64-apple-ios-simulator -isysroot /sdk")
        );
        let device = tools.cargo_env("aarch64-apple-ios", Path::new("/sdk"));
        let clang_args = device
            .iter()
            .find(|(name, _)| name == "BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_ios");
        assert_eq!(
            clang_args.map(|(_, v)| v.to_string_lossy().into_owned()),
            Some("--target=arm64-apple-ios -isysroot /sdk".into())
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
