import SwiftUI

private struct Prerequisites: Sendable {
    let tools: Bool
    let rosetta: Bool
    let brew: Bool
    let metal: Bool
    let freeGB: Int?
    let mscArm64: Bool
    let mscInstaller: URL?
    let autoLoader: URL?
    let signingMatch: String?
    let udid: String?
    let autoGptk: URL?

    static func inspect() -> Self {
        func succeeds(_ command: String, _ arguments: [String]) -> Bool {
            let process = Process()
            process.executableURL = URL(fileURLWithPath: command)
            process.arguments = arguments
            process.standardOutput = FileHandle.nullDevice
            process.standardError = FileHandle.nullDevice
            do { try process.run() } catch { return false }
            process.waitUntilExit()
            return process.terminationStatus == 0
        }
        func output(_ command: String, _ arguments: [String]) -> String? {
            let process = Process()
            let pipe = Pipe()
            process.executableURL = URL(fileURLWithPath: command)
            process.arguments = arguments
            process.standardOutput = pipe
            process.standardError = FileHandle.nullDevice
            do { try process.run() } catch { return nil }
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            guard process.terminationStatus == 0 else { return nil }
            return String(decoding: data, as: UTF8.self)
        }
        let home = URL(fileURLWithPath: NSHomeDirectory())
        let downloads = home.appendingPathComponent("Downloads")
        let dlFiles: [URL] = ((try? FileManager.default.contentsOfDirectory(
            at: downloads, includingPropertiesForKeys: [.contentModificationDateKey], options: [.skipsHiddenFiles])) ?? [])
            .sorted {
                let d0 = (try? $0.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                let d1 = (try? $1.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                return d0 > d1
            }
        let mscCandidates = [Settings.arm64MscLib] + Settings.crossOverPreviewMscPaths
        let mscArm64 = mscCandidates.contains { url in
            FileManager.default.fileExists(atPath: url.path)
                && (output("/usr/bin/file", [url.path])?.contains("arm64") == true)
        }
        let mscInstaller = dlFiles.first { url in
            let n = url.lastPathComponent.lowercased()
            return n.contains("metal") && n.contains("shader") && n.contains("converter")
                && (n.hasSuffix(".pkg") || n.hasSuffix(".dmg"))
        }
        let cfgLoader = home.appendingPathComponent(".config/winmac-macos/wine.app")
        var isDir: ObjCBool = false
        let autoLoader: URL? = (FileManager.default.fileExists(atPath: cfgLoader.path, isDirectory: &isDir) && isDir.boolValue)
            ? cfgLoader
            : dlFiles.first { url in
                let n = url.lastPathComponent.lowercased()
                return n.hasPrefix("wine-arm64-loader") && n.hasSuffix(".zip")
            } ?? Settings.crossOverPreviewLoaders.first { url in
                var dir: ObjCBool = false
                return FileManager.default.fileExists(atPath: url.path, isDirectory: &dir) && dir.boolValue
            }
        let autoGptk = dlFiles.first { url in
            let n = url.lastPathComponent
            return n.hasPrefix("Game_Porting_Toolkit") && n.hasSuffix(".dmg")
        }
        var udid: String? = nil
        var signingMatch: String? = nil
        if Settings.arm64Supported {
            if let hw = output("/usr/sbin/system_profiler", ["SPHardwareDataType"]) {
                for line in hw.split(separator: "\n") where line.contains("Provisioning UDID:") {
                    udid = line.split(separator: ":").last.map { $0.trimmingCharacters(in: .whitespaces) }
                    break
                }
            }
            let py = """
            import datetime, glob, hashlib, os, plistlib, re, subprocess, sys
            udid = sys.argv[1].strip()
            try:
                id_out = subprocess.check_output(["security", "find-identity", "-v", "-p", "codesigning"], stderr=subprocess.DEVNULL, text=True)
            except Exception:
                sys.exit(0)
            ids = []
            for line in id_out.splitlines():
                m = re.match(r'^\\s*\\d+\\)\\s+([0-9A-Fa-f]{40})\\s+"([^"]+)"', line)
                if m and (m.group(2).startswith("Apple Development:") or m.group(2).startswith("Developer ID Application:")):
                    ids.append((m.group(1).upper(), m.group(2)))
            if not ids:
                sys.exit(0)
            cands = []
            for pat in (
                os.path.expanduser("~/.config/winmac-macos/*.provisionprofile"),
                os.path.expanduser("~/Downloads/*.provisionprofile"),
                os.path.expanduser("~/Library/MobileDevice/Provisioning Profiles/*.provisionprofile"),
                os.path.expanduser("~/Library/Developer/Xcode/UserData/Provisioning Profiles/*.provisionprofile"),
            ):
                cands.extend(sorted(glob.glob(pat), key=os.path.getmtime, reverse=True))
            now = datetime.datetime.now(datetime.timezone.utc)
            for path in cands:
                try:
                    pl = plistlib.loads(subprocess.check_output(["security", "cms", "-D", "-i", path], stderr=subprocess.DEVNULL))
                except Exception:
                    continue
                ent = pl.get("Entitlements", {})
                if not ent.get("com.apple.developer.cross-architecture-support"):
                    continue
                exp = pl.get("ExpirationDate")
                if exp is not None:
                    if exp.tzinfo is None:
                        exp = exp.replace(tzinfo=datetime.timezone.utc)
                    if exp < now:
                        continue
                app_id = ent.get("com.apple.application-identifier", "")
                bundle = app_id.split(".", 1)[1] if "." in app_id else app_id
                if not bundle or "*" in bundle:
                    continue
                devs = pl.get("ProvisionedDevices", [])
                if udid and devs and udid not in devs:
                    continue
                sha1s = {hashlib.sha1(c).hexdigest().upper() for c in pl.get("DeveloperCertificates", [])}
                hit = next((name for s, name in ids if s in sha1s), None)
                if hit:
                    print(f"{os.path.basename(path)} ({hit})")
                    sys.exit(0)
            try:
                if subprocess.run(["xcodebuild", "-version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
                    xprefs = plistlib.loads(subprocess.check_output(["defaults", "export", "com.apple.dt.Xcode", "-"], stderr=subprocess.DEVNULL))
                    paid = []
                    for acct in xprefs.get("IDEProvisioningTeamByIdentifier", {}).values():
                        for t in acct:
                            tid = t.get("teamID")
                            if not t.get("isFreeProvisioningTeam") and tid and tid not in paid:
                                paid.append(tid)
                    if paid:
                        valid = {s for s, _ in ids}
                        certs = subprocess.run(["security", "find-certificate", "-a", "-Z", "-c", "Apple Development", "-p"], capture_output=True, text=True).stdout
                        cert_teams = set()
                        for sha1, pem in re.findall(r"SHA-1 hash:\\s*([0-9A-Fa-f]{40})\\n(-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----)", certs, re.S):
                            if sha1.upper() not in valid:
                                continue
                            subj = subprocess.run(["openssl", "x509", "-noout", "-subject", "-nameopt", "RFC2253"], input=pem, capture_output=True, text=True).stdout
                            m = re.search(r"(?:^|[,=\\s])OU=([A-Z0-9]{10})\\b", subj)
                            if m:
                                cert_teams.add(m.group(1))
                        for t in paid:
                            if t in cert_teams:
                                print(f"Xcode auto-provisioning (team {t})")
                                sys.exit(0)
            except Exception:
                pass
            """
            if let match = output("/usr/bin/python3", ["-c", py, udid ?? ""])?.trimmingCharacters(in: .whitespacesAndNewlines),
               !match.isEmpty {
                signingMatch = match
            }
        }
        let bytes = try? root.resourceValues(forKeys: [.volumeAvailableCapacityKey]).volumeAvailableCapacity
        return Self(tools: succeeds("/usr/bin/xcode-select", ["-p"]),
                    rosetta: succeeds("/usr/bin/arch", ["-x86_64", "/usr/bin/true"]),
                    brew: Settings.baseEnvironment["PATH"]!.split(separator: ":").contains {
                        fm.isExecutableFile(atPath: String($0) + "/brew")
                    }, metal: succeeds("/usr/bin/xcrun", ["-f", "metal"]), freeGB: bytes.map { $0 >> 30 },
                    mscArm64: mscArm64, mscInstaller: mscInstaller, autoLoader: autoLoader,
                    signingMatch: signingMatch, udid: udid, autoGptk: autoGptk)
    }
}

/// The extracted WinMac folder when macOS runs a translocated copy of the app, quoted for the shell.
private let originalFolder: String? = {
    typealias Original = @convention(c) (CFURL, UnsafeMutablePointer<Unmanaged<CFError>?>?) -> Unmanaged<CFURL>?
    guard let lib = dlopen("/System/Library/Frameworks/Security.framework/Security", RTLD_LAZY),
          let sym = dlsym(lib, "SecTranslocateCreateOriginalPathForURL"),
          let url = unsafeBitCast(sym, to: Original.self)(Bundle.main.bundleURL as CFURL, nil)?.takeRetainedValue()
    else { return nil }
    let folder = (url as URL).deletingLastPathComponent().path
    return "'" + folder.replacingOccurrences(of: "'", with: "'\\''") + "'"
}()

private struct LoaderCheck: Equatable, Sendable {
    let url: URL
    let problem: String?
}

struct SetupGuide: View {
    @ObservedObject var s: Session
    let showSession: () -> Void
    @State private var prerequisites: Prerequisites?
    @State private var revision = 0
    @State private var confirm = false
    @State private var expand = false
    @State private var confirmFSR = false
    @State private var confirmARM64 = false
    @State private var loaderCheck: LoaderCheck?
    // The optional FSR 4 step was put off. It stays on this page as one line and can be installed any time.
    @AppStorage("fsrSkipped") private var fsrSkipped = false
    @AppStorage("arm64Skipped") private var arm64Skipped = false

    private var hasSource: Bool {
        fm.isReadableFile(atPath: root.appendingPathComponent("setup.sh").path)
            && fm.fileExists(atPath: root.appendingPathComponent("Cargo.toml").path)
    }

    var body: some View {
        Group {
            setup
            if !s.needsSetup && !root.path.contains("/AppTranslocation/") { fsr }
            if hasSource && !root.path.contains("/AppTranslocation/") { arm64 }
        }
    }

    /// The optional Native ARM64 Wine runtime: runs Wine 12 + ARM64EC without Rosetta 2 on macOS 27+.
    @ViewBuilder var arm64: some View {
        let installed = s.arm64Installed
        let crossArch = s.arm64CrossArch
        let outdated = installed && s.arm64Outdated
        let supported = Settings.arm64Supported
        let activeGptk = s.arm64Dmg ?? s.dmg ?? prerequisites?.autoGptk
        let activeLoader = s.arm64Loader ?? prerequisites?.autoLoader
        let loaderTaskID = (installed || !supported) ? "" : "\(revision):\(activeLoader?.path ?? "")"
        Panel {
            HStack {
                Text("Native ARM64 Wine").font(.title3.bold())
                Text("Optional · macOS 27+").font(.callout).foregroundStyle(.secondary)
                Spacer()
                if installed {
                    Button(outdated ? "Update" : "Reinstall") { confirmARM64 = true }.disabled(s.running)
                } else if arm64Skipped && supported {
                    Button("Install") { arm64Skipped = false }.disabled(s.running)
                }
            }
            if !supported {
                Text("Native ARM64 Wine requires macOS 27 or newer (for Apple’s cross-architecture-support entitlement). Rosetta 2 runs on this Mac.")
                    .foregroundStyle(.secondary)
            } else if s.settingUp {
                Button("View progress") { showSession() }.buttonStyle(.link)
            } else if installed {
                if outdated {
                    row("Out of date: its sound can start to stutter while you play. Update takes a few minutes, up to 20.", false)
                }
                if crossArch {
                    row("Installed with Apple CrossArchitecture.framework. Choose Native ARM64 (CrossArch) under Performance → Wine runtime.", true)
                } else {
                    row("Installed with FEX-darwin. Choose Native ARM64 (FEX) under Performance → Wine runtime.", true)
                    Text("Optional: add Apple Game Porting Toolkit 4.0 beta 4+ .dmg to upgrade from FEX to Apple CrossArchitecture.framework.")
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    HStack {
                        Link("Download GPTK 4 from Apple ↗", destination: URL(string: "https://developer.apple.com/download/all/?q=game%20porting%20toolkit")!)
                        Button("Choose .dmg…") { s.choose("arm64dmg") }
                        if let activeGptk {
                            Text(activeGptk.lastPathComponent).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                            Button("Upgrade to CrossArchitecture") { confirmARM64 = true }
                                .buttonStyle(.borderedProminent)
                                .disabled(s.running)
                        }
                    }
                }
            } else if arm64Skipped {
                Text("Skipped. Rosetta 2 runs the game until you install Native ARM64 Wine.").foregroundStyle(.secondary)
            } else {
                Text("Runs WinMac’s Wine host, GPU translation and Metal bridge natively on Apple Silicon without Rosetta 2, lowering CPU overhead and frame-time spikes. First setup takes about 20 minutes and 20 GB free. Rosetta 2 stays intact and remains the default.")
                    .fixedSize(horizontal: false, vertical: true)
                if let info = prerequisites {
                    let space = (info.freeGB ?? 20) >= 20 || installed
                    let loader = s.arm64Loader ?? info.autoLoader
                    let loaderValid = loader != nil && loaderCheck?.url == loader && loaderCheck?.problem == nil
                    // With no loader or profile of the user's own, setup fetches a signed loader (fetch-arm64-loader.sh).
                    let hasSigning = loader != nil ? loaderValid : true
                    row("Xcode Command Line Tools", info.tools)
                    if !info.tools { command("xcode-select --install") }
                    row("Homebrew", info.brew)
                    if !info.brew { Link("Install Homebrew, then check again ↗", destination: URL(string: "https://brew.sh/")!) }
                    if let gb = info.freeGB { row("\(gb) GB available on this disk (20 GB needed)", space) }
                    Divider()
                    row("Apple Metal Shader Converter (arm64)", info.mscArm64)
                    if !info.mscArm64 {
                        Text("D3DMetal’s converter is x86_64-only. Install Apple’s standalone Metal Shader Converter (.pkg asks for your macOS password to install /usr/local/lib/libmetalirconverter.dylib), then click Check again.")
                            .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                        HStack {
                            Link("Download from Apple ↗", destination: URL(string: "https://developer.apple.com/metal/shader-converter/")!)
                            if let pkg = info.mscInstaller {
                                Button("Open \(pkg.lastPathComponent)") { NSWorkspace.shared.open(pkg) }
                            }
                        }
                    }
                    Divider()
                    if let loader {
                        if loaderCheck?.url != loader {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text("Checking wine.app loader: \(loader.lastPathComponent)…")
                                    .foregroundStyle(.secondary)
                            }
                        } else if let problem = loaderCheck?.problem {
                            row("Incompatible wine.app loader: \(loader.lastPathComponent)", false)
                            Text(problem)
                                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                        } else {
                            row("Pre-signed wine.app loader: \(loader.lastPathComponent)", true)
                        }
                    } else if let prof = s.arm64Profile {
                        row("Provisioning profile selected: \(prof.lastPathComponent)", true)
                    } else {
                        row("Signed ARM64 Wine loader: downloaded during setup (about 4 MB)", true)
                        Text("Nothing to sign. To use a loader of your own instead, choose a notarized wine.app or a .provisionprofile from a paid Apple Developer team.")
                            .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    }
                    HStack {
                        Button("Choose wine.app / .zip…") { s.choose("loader") }
                        if s.arm64Loader != nil { Button("Clear") { s.arm64Loader = nil } }
                        Button("Choose .provisionprofile…") { s.choose("provisionprofile") }
                        if s.arm64Profile != nil { Button("Clear") { s.arm64Profile = nil } }
                    }
                    Divider()
                    if let activeGptk {
                        row("Apple CrossArchitecture disk image: \(activeGptk.lastPathComponent)", true)
                        HStack {
                            Button("Choose different .dmg…") { s.choose("arm64dmg") }
                            if s.arm64Dmg != nil { Button("Clear") { s.arm64Dmg = nil } }
                        }
                    } else {
                        Text("Optional: Apple Game Porting Toolkit 4.0 beta 4+ .dmg enables Apple CrossArchitecture.framework (faster than FEX). Without it, setup installs FEX-darwin and you can upgrade anytime.")
                            .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                        HStack {
                            Link("Download GPTK 4 from Apple ↗", destination: URL(string: "https://developer.apple.com/download/all/?q=game%20porting%20toolkit")!)
                            Button("Choose .dmg…") { s.choose("arm64dmg") }
                        }
                    }
                    HStack {
                        Button("Install Native ARM64 Wine") { confirmARM64 = true }
                            .buttonStyle(.borderedProminent)
                            .disabled(s.running || !info.tools || !info.brew || !space || !info.mscArm64 || !hasSigning)
                        Button("Skip for now") { arm64Skipped = true }
                    }
                } else {
                    ProgressView("Checking ARM64 prerequisites…")
                }
            }
        }
        .task(id: loaderTaskID) {
            guard !installed, supported, let loader = s.arm64Loader ?? prerequisites?.autoLoader else {
                loaderCheck = nil
                return
            }
            loaderCheck = nil
            let problem = await Task.detached { Settings.arm64LoaderProblem(root: root, loader: loader) }.value
            if !Task.isCancelled { loaderCheck = LoaderCheck(url: loader, problem: problem) }
        }
        .alert(installed ? "Update Native ARM64 Wine?" : "Install Native ARM64 Wine?", isPresented: $confirmARM64) {
            Button("Cancel", role: .cancel) {}
            Button(installed ? "Run setup" : "Install and build") { arm64Skipped = false; s.installARM64(); showSession() }
        } message: {
            Text("This runs tools/macos/setup-arm64.sh from \(root.path). It installs Homebrew build tools, downloads llvm-mingw and the ARM64EC SDK, builds native ARM64 Wine 12 + FEX and the ARM64 Metal bridge, and leaves Rosetta 2 untouched. Allow about 20 minutes and 20 GB on the first run. If self-signing, allow the macOS Keychain prompt. Keep WinMac open.")
        }
    }

    /// The optional FSR 4 upscaler: offered once WinMac itself is set up, and skippable.
    @ViewBuilder var fsr: some View {
        let installed = s.fsrInstalled
        let recent = ProcessInfo.processInfo.isOperatingSystemAtLeast(.init(majorVersion: 26, minorVersion: 0, patchVersion: 0))
        Panel {
            HStack {
                Text("FSR 4 upscaler").font(.title3.bold())
                Text("Optional").font(.callout).foregroundStyle(.secondary)
                Spacer()
                if installed { Button("Reinstall") { confirmFSR = true }.disabled(s.running) }
                else if fsrSkipped { Button("Install") { confirmFSR = true }.disabled(s.running || !recent || prerequisites?.metal != true) }
            }
            if installed {
                row("Installed. Graphics → Upscaler uses FSR 4 Lite unless you choose another."
                    + (Settings.fsrNative ? "" : " It costs more GPU time on M1 to M4 than on M5; MetalFX temporal is on the same menu."), true)
                if !s.fsrReducedGrid {
                    Text("This is the port’s v3.2 release and it keeps working as it is. Reinstall downloads v4.7 (31 MB), which adds the two reduced-grid choices on Graphics → Upscaler.")
                        .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
            } else if !recent {
                Text("FSR 4 needs macOS 26 or newer. MetalFX temporal upscales on this Mac.").foregroundStyle(.secondary)
            } else if s.settingUp {
                Button("View progress") { showSession() }.buttonStyle(.link)
            } else {
                if fsrSkipped {
                    Text("Skipped. MetalFX temporal upscales until you install it.").foregroundStyle(.secondary)
                } else {
                    Text("AMD’s FSR 4 keeps thin details such as overhead wires steady while the camera moves. Installing takes about a minute and downloads 31 MB from a community Metal port’s release; about 120 MB is kept in your Library folder. Without it, MetalFX temporal upscales as before."
                         + (Settings.fsrNative ? "" : " On M1 to M4 it costs more GPU time than on M5; once installed it is the default, and MetalFX temporal stays a choice on Graphics → Upscaler."))
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let info = prerequisites, !info.metal {
                    row("Xcode Metal toolchain", false)
                    command("xcodebuild -downloadComponent MetalToolchain")
                }
                if !fsrSkipped {
                    HStack {
                        Button("Install FSR 4") { confirmFSR = true }
                            .buttonStyle(.borderedProminent)
                            .disabled(s.running || prerequisites?.metal != true)
                        Button("Skip for now") { fsrSkipped = true }
                    }
                }
            }
        }
        .alert(installed ? "Reinstall FSR 4?" : "Install FSR 4?", isPresented: $confirmFSR) {
            Button("Cancel", role: .cancel) {}
            Button("Download and install") { fsrSkipped = false; s.installFSR(); showSession() }
        } message: {
            Text("This runs tools/macos/fsr4/install.sh from \(root.path). It downloads the FSR 4 Metal port’s v4.7 release from GitHub, which includes AMD’s model data, into \(Settings.fsrDownload.path), compiles it for this Mac and builds a second Metal bridge. Quit the game first. Keep WinMac open.")
        }
    }

    @ViewBuilder var setup: some View {
        let files = s.checks
        let missing = files.contains { !$0.1 }
        let source = fm.isReadableFile(atPath: root.appendingPathComponent("setup.sh").path)
            && fm.fileExists(atPath: root.appendingPathComponent("Cargo.toml").path)
        let needsToolkit = !fm.fileExists(atPath: root.appendingPathComponent("target/wine-cx/lib/external/D3DMetal.framework").path)
        Panel {
            HStack {
                Text(missing ? "Set up WinMac" : "Installed components").font(.title3.bold())
                Spacer()
                Button("Check again") { revision += 1 }
            }
            if root.path.contains("/AppTranslocation/") {
                Text("macOS is running a temporary copy of WinMac because the downloaded folder is still quarantined, so WinMac can’t see setup.sh. Quit WinMac, run this in Terminal (adjust the path if you extracted the folder elsewhere), then open WinMac.app again:")
                command("xattr -dr com.apple.quarantine \(originalFolder ?? "~/Downloads/WinMac")")
            } else if !source {
                Text("WinMac can’t find its source files. Extract the entire WinMac folder to a writable location. Keep WinMac.app beside setup.sh. If you only have the app, download the complete project.")
                Link("Get WinMac on GitHub ↗", destination: URL(string: "https://github.com/sahib453/WinMac")!)
            } else {
                ForEach(files, id: \.0) { name, ok in
                    row(name, ok)
                }
                HStack {
                    Button("Show WinMac folder") { NSWorkspace.shared.open(root) }
                    Button("Read setup guide") { NSWorkspace.shared.open(root.appendingPathComponent("README.md")) }
                    if !missing { Button(expand ? "Hide setup" : "Review setup") { expand.toggle() } }
                }
                if s.settingUp {
                    Button("View setup progress") { showSession() }.buttonStyle(.link)
                } else if missing || expand {
                    Divider()
                    Text("First setup takes about an hour and needs internet, 15 GB of free space and a Mac with at least 16 GB of memory.")
                    if let info = prerequisites {
                        row("Rosetta 2", info.rosetta)
                        if !info.rosetta { command("softwareupdate --install-rosetta") }
                        row("Xcode Command Line Tools", info.tools)
                        if !info.tools { command("xcode-select --install") }
                        row("Homebrew", info.brew)
                        if !info.brew { Link("Install Homebrew, then check again ↗", destination: URL(string: "https://brew.sh/")!) }
                        let space = (info.freeGB ?? 15) >= 15 || fm.isExecutableFile(atPath: root.appendingPathComponent("target/wine-cx/bin/wine").path)
                        if let gb = info.freeGB { row("\(gb) GB available on this disk", space) }
                        if needsToolkit {
                            Divider()
                            Text("Apple Game Porting Toolkit").font(.headline)
                            Text("Sign in on Apple’s website and download the latest Game Porting Toolkit .dmg. Leave it unopened and select it here. WinMac needs its shader tools for native Metal.")
                            Link("Download from Apple ↗", destination: URL(string: "https://developer.apple.com/games/game-porting-toolkit/")!)
                            HStack {
                                Button("Choose .dmg…") { s.choose("dmg") }
                                Text(s.dmg?.lastPathComponent ?? "No disk image selected").lineLimit(1).truncationMode(.middle)
                            }
                        }
                        Button("Run setup") { confirm = true }
                            .buttonStyle(.borderedProminent)
                            .disabled(s.running || !info.tools || !info.rosetta || !info.brew || !space || (needsToolkit && s.dmg == nil))
                    } else {
                        ProgressView("Checking this Mac…")
                    }
                }
            }
        }
        .task(id: revision) {
            prerequisites = nil
            let result = await Task.detached { Prerequisites.inspect() }.value
            if !Task.isCancelled { prerequisites = result }
        }
        .alert("Run setup on this Mac?", isPresented: $confirm) {
            Button("Cancel", role: .cancel) {}
            Button("Install and build") { s.setup(); showSession() }
        } message: {
            Text("This runs setup.sh from \(root.path). Only continue if you trust this folder. Setup installs missing Homebrew packages and Rust tools, downloads and builds Wine, and installs the required toolkit components. Allow about an hour and 15 GB for the first build. Keep WinMac open.")
        }
    }

    func row(_ label: String, _ ready: Bool) -> some View {
        Label(label, systemImage: ready ? "checkmark.circle.fill" : "exclamationmark.triangle")
            .foregroundStyle(ready ? mint : .orange)
    }

    func command(_ text: String) -> some View {
        HStack {
            Text("Run in Terminal").foregroundStyle(.secondary)
            Text(text).font(.system(.callout, design: .monospaced)).textSelection(.enabled)
            Button("Copy") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
            }
        }
    }
}
