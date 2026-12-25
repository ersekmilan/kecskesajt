import SwiftUI

@main
struct WinMacApp: App {
    @StateObject private var session = Session()
    @StateObject private var updater = Updater()
    var body: some Scene {
        Window("WinMac", id: "main") {
            Launcher(s: session, updater: updater)
                .onAppear { if !session.profile.isolated { updater.check() } }
                .frame(minWidth: 870, minHeight: 640)
                .preferredColorScheme(.dark).tint(mint)
                .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in session.cleanUp() }
        }
        .defaultSize(width: 980, height: 750)
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentMinSize)
        .commands {
            CommandGroup(after: .appInfo) {
                Button(updater.checking ? "Checking for Updates…" : "Check for Updates…") {
                    updater.check(manual: true)
                    NSApp.windows.first { $0.title == "WinMac" }?.makeKeyAndOrderFront(nil)
                }.disabled(updater.checking || updater.installing)
            }
        }
    }
}

enum Page: String, CaseIterable {
    case play = "Play", graphics = "Graphics", controls = "Controls", performance = "Performance"
    case presets = "Configs"
    case system = "System", session = "Session", advanced = "Advanced", support = "Help"
    var icon: String {
        switch self {
        case .play: "play.fill"
        case .graphics: "display"
        case .controls: "gamecontroller"
        case .performance: "gauge.with.dots.needle.50percent"
        case .presets: "square.grid.2x2"
        case .system: "macwindow"
        case .session: "text.alignleft"
        case .advanced: "slider.horizontal.3"
        case .support: "questionmark.circle"
        }
    }
}

struct Launcher: View {
    @ObservedObject var s: Session
    @ObservedObject var updater: Updater
    @State private var page = Page.play
    @State private var warn = false
    @State private var reset = false
    @State private var search = ""
    @State private var copied = false
    @State private var firstVisit = true
    static let switches = Bundle.main.url(forResource: "switches", withExtension: "txt")
        .flatMap { try? String(contentsOf: $0, encoding: .utf8) }?
        .split(separator: "\n").map(String.init) ?? []

    var body: some View {
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    Image(systemName: "mountain.2.fill").foregroundStyle(mint)
                    Text("WinMac").bold()
                }.font(.title).padding(.leading, 12).padding(.bottom, 26)
                ForEach(Page.allCases, id: \.self) { item in
                    if item == .support { Spacer() }
                    if item == .system { Divider().padding(.vertical, 12) }
                    Button { page = item } label: {
                        HStack(spacing: 10) {
                            Image(systemName: item.icon).frame(width: 22)
                            Text(item.rawValue)
                            Spacer()
                        }.padding(.horizontal, 12).padding(.vertical, 9).contentShape(Rectangle())
                            .background(item == page ? mint.opacity(0.12) : .clear, in: RoundedRectangle(cornerRadius: 10))
                    }.buttonStyle(.plain).foregroundStyle(item == page ? mint : .white.opacity(0.78))
                }
                // Links, not pages: the community server, then Support with its two ways to give attached under it.
                Link(destination: URL(string: "https://fluxer.gg/z1ZmC3sG")!) {
                    HStack(spacing: 10) {
                        Image(systemName: "person.2").frame(width: 22)
                        Text("Community")
                        Spacer()
                        Image(systemName: "arrow.up.right").font(.caption)
                    }.padding(12).contentShape(Rectangle())
                }.buttonStyle(.plain).foregroundStyle(.white.opacity(0.78))
                Divider().padding(.vertical, 8)
                HStack(spacing: 10) {
                    Image(systemName: "heart.fill").foregroundStyle(.red).frame(width: 22)
                    Text("Support").bold()
                }.padding(.horizontal, 12).padding(.bottom, 4)
                VStack(spacing: 6) {
                    Link(destination: URL(string: "https://buymeacoffee.com/sahib453")!) {
                        Label("Buy Me a Coffee", systemImage: "cup.and.saucer.fill").font(.headline)
                            .foregroundStyle(.black)
                            .frame(maxWidth: .infinity).frame(height: 44)
                            .background(Color(red: 1, green: 0.867, blue: 0), in: RoundedRectangle(cornerRadius: 10))
                    }.buttonStyle(.plain).help("Buy the maintainer a coffee")
                    Link(destination: URL(string: "https://github.com/sponsors/sahib453")!) {
                        Label("GitHub Sponsors", systemImage: "heart.fill").font(.headline).foregroundStyle(.white)
                            .frame(maxWidth: .infinity).frame(height: 44)
                            .background(.red, in: RoundedRectangle(cornerRadius: 10))
                    }.buttonStyle(.plain).help("Sponsor the project on GitHub")
                }.padding(.leading, 12)
                Divider().padding(.vertical, 12)
                HStack {
                    Label(s.status, systemImage: "circle.fill").foregroundStyle(s.running ? mint : .secondary)
                    Spacer()
                    if let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String {
                        Text("v" + version).foregroundStyle(.secondary)
                    }
                }.font(.caption).padding(.horizontal, 12)
            }.padding(.horizontal, 14).padding(.top, 42).padding(.bottom, 24).frame(width: 195).background(slate.opacity(0.6))
            VStack(spacing: 0) {
                HStack {
                    Text(page.rawValue).font(.system(size: 28, weight: .bold))
                    if s.profile.isolated { Label("Separate profile", systemImage: "person.crop.circle").foregroundStyle(mint) }
                    Spacer()
                    if page == .play {
                        Text("\(ProcessInfo.processInfo.physicalMemory >> 30) GB   /   macOS \(ProcessInfo.processInfo.operatingSystemVersion.majorVersion)")
                            .foregroundStyle(.secondary)
                    } else if page != .support && page != .session && page != .presets {
                        Button("Reset launch options") { reset = true }.buttonStyle(.link)
                    }
                }.padding(.top, 36).padding(.horizontal, 32).padding(.bottom, 18)
                if let release = updater.available {
                    HStack {
                        if updater.installing {
                            ProgressView().controlSize(.small)
                            Text(release.mirror == nil ? "Installing \(release.tag_name)… Keep WinMac open."
                                 : "Building \(release.tag_name) from the mirror (a few minutes)… Keep WinMac open.")
                        } else {
                            Text("WinMac \(release.tag_name) is available.").bold()
                            if release.mirror != nil {
                                Text("From the mirror, as GitHub didn’t answer.").foregroundStyle(.secondary)
                            }
                            Spacer()
                            if release.mirror == nil {
                                Link("Release notes",
                                     destination: URL(string: "https://github.com/sahib453/WinMac/releases/latest")!)
                            }
                            Button("Later") { updater.available = nil }
                            Button("Update & Restart") { updater.install() }
                                .buttonStyle(.borderedProminent)
                                .disabled(s.profile.isolated || s.running || updater.checking)
                                .help("Finish setup or stop the game before updating.")
                        }
                    }.padding(12).background(mint.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
                        .padding(.horizontal, 32).padding(.bottom, 12)
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        switch page {
                        case .play: play
                        case .graphics:
                            options(display)
                            HStack(spacing: 10) {
                                Button("Prepare all pipelines") {
                                    s.start(prewarmMode: "pipelines")
                                    if s.running { page = .session }
                                }.disabled(s.running || s.needsSetup || s.settings.exe.isEmpty)
                                Button("Prepare recent pipelines") {
                                    s.start(prepareRecent: true)
                                    if s.running { page = .session }
                                }.disabled(s.running || s.needsSetup || s.settings.exe.isEmpty)
                            }
                            Text("Prepare all pipelines prebuilds every graphics and compute pipeline from the shader pack ahead of play; Prepare recent pipelines rebuilds only the pipelines used in earlier sessions. Both leave your Play settings unchanged.")
                                .foregroundStyle(.secondary)
                            heading("World detail")
                            options(world)
                            heading("Screen effects")
                            options(screenEffects)
                            Text("Off leaves an effect out of the shaders that make it. A change takes effect on the next start, which translates those few shaders again.")
                                .foregroundStyle(.secondary)
                        case .controls:
                            Controls(settings: s.settings)
                            options(inputOptions.filter { opt in s.settings.active.contains { $0.id == opt.id } })
                        case .performance: options(memoryOptions)
                        case .presets: CommunityPresets(s: s)
                        case .system: system
                        case .session: session
                        case .advanced: advanced
                        case .support: support
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 32).padding(.bottom, 28)
                }.id(page)
            }
        }.background(ink).ignoresSafeArea()
        .onAppear {
            if firstVisit && s.needsSetup { page = .system }
            firstVisit = false
        }
        .disabled(updater.installing)
        .alert("WinMac Updates", isPresented: Binding(get: { updater.notice != nil }, set: { if !$0 { updater.notice = nil } })) {
            Button("OK", role: .cancel) {}
        } message: { Text(updater.notice ?? "") }
        .alert("Shader warm-up", isPresented: $warn) {
            Button("Cancel", role: .cancel) {}
            Button("Start game") { s.start() }
        } message: { Text(shaderAdvice) }
        .alert("WinMac", isPresented: Binding(get: { s.error != nil }, set: { if !$0 { s.error = nil } })) {
            Button("View session") { page = .session }
            Button("OK", role: .cancel) {}
        } message: { Text(s.error ?? "") }
        .alert("Reset all launch options?", isPresented: $reset) {
            Button("Cancel", role: .cancel) {}
            Button("Reset", role: .destructive) { s.settings = s.profile.reset(s.settings) }
        } message: { Text("Restore launch defaults on the next start. Paths and saved F10 choices stay unchanged.") }
    }

    func heading(_ text: String) -> some View {
        Text(text.uppercased()).font(.caption.bold()).tracking(1.6).foregroundStyle(.secondary).padding(.top, 5)
    }

    func options(_ list: [Option]) -> some View {
        let active = Set(s.settings.active.map(\.id))
        return Panel {
            ForEach(list) { opt in
                if opt.id != list.first?.id { Divider() }
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(opt.name).fontWeight(.medium)
                        let hint = opt.id == "RAYS" ? s.settings.lightingHint
                            : opt.id == upscaler.id ? s.settings.upscalerHint(fsrInstalled: s.fsrInstalled)
                            : opt.id == wineRuntime.id ? s.settings.runtimeHint(arm64Installed: s.arm64Installed, crossArch: s.arm64CrossArch, outdated: s.arm64Outdated)
                            : opt.hint
                        if !hint.isEmpty { Text(hint).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
                    }
                    Spacer()
                    Picker(opt.name, selection: Binding<String?>(
                        get: { s.settings.values[opt.id] }, set: { selection in
                            s.settings.values[opt.id] = selection
                            if let size = s.settings.values["WINMAC_OUTPUT"], !s.settings.supportsOutput(size) {
                                s.settings.values["WINMAC_OUTPUT"] = nil
                            }
                        }
                    )) {
                        let fsr = opt.id != upscaler.id || s.fsrInstalled
                        let grid = opt.id != upscaler.id || s.fsrReducedGrid
                        let label = opt.id == "WINMAC_PROMPTS" ? s.settings.padDefault(opt) : opt.defaultLabel
                        Text(opt.id == upscaler.id ? s.settings.upscalerDefault(fsrInstalled: fsr) : label).tag(nil as String?)
                        ForEach(opt.id == upscaler.id ? s.settings.upscalerChoices : opt.choices, id: \.0) { value, label in
                            let itemLabel = opt.id == wineRuntime.id
                                ? s.settings.runtimeLabel(value, label, arm64Installed: s.arm64Installed, crossArch: s.arm64CrossArch)
                                : s.settings.upscalerLabel(value, label, fsrInstalled: fsr, reducedGrid: grid)
                            let runtimeDisabled = opt.id == wineRuntime.id && (
                                (value == "arm64-crossarch" && (!s.arm64Installed || !s.arm64CrossArch))
                                || (value == "arm64-fex" && !s.arm64Installed))
                            Text(itemLabel).tag(Optional(value))
                                .disabled((opt.id == "WINMAC_OUTPUT" && !s.settings.supportsOutput(value))
                                          || (!fsr && value.hasPrefix("fsr4-"))
                                          || (!grid && Settings.needsReducedGrid(value))
                                          || runtimeDisabled)
                        }
                    }.labelsHidden().frame(width: 175).disabled(!active.contains(opt.id))
                }.help(opt.id)
                if opt.id == "WINMAC_KEYMAP" {
                    Divider()
                    DualSenseControls(settings: $s.settings, seed: s.profile.seed)
                }
            }
        }
    }

    var play: some View {
        Group {
            VStack(alignment: .leading, spacing: 12) {
                Text("LOCAL GAME").tracking(1.8).font(.caption.bold()).foregroundStyle(mint)
                Text(s.settings.exe.isEmpty ? "Choose your game" : URL(fileURLWithPath: s.settings.exe).deletingPathExtension().lastPathComponent)
                    .font(.system(size: 27, weight: .bold)).lineLimit(1).truncationMode(.middle)
                HStack(spacing: 16) {
                    Button {
                        if s.running { page = .session }
                        else if s.needsSetup { page = .system }
                        else if s.settings.exe.isEmpty { s.choose("exe") }
                        else if let issue = s.settings.problem(root: root) { s.error = issue }
                        else { warn = true }
                    } label: {
                        Label(s.running ? "View session" : s.needsSetup ? "Set up WinMac" : s.settings.exe.isEmpty ? "Choose .exe" : "Play game",
                              systemImage: s.running ? "waveform" : s.settings.exe.isEmpty ? "folder.fill" : "play.fill")
                    }.buttonStyle(Primary())
                    if !s.settings.exe.isEmpty { Button("Change game") { s.choose("exe") }.buttonStyle(.plain) }
                }.padding(.top, 6)
            }.padding(26).frame(maxWidth: .infinity, alignment: .leading).background(Skyline()).clipShape(RoundedRectangle(cornerRadius: 18))
            if s.settings.values["WINMAC_SETTINGS_MENU"] != "0" {
                Label("Press F10 (or fn + F10) in game to change quick settings.", systemImage: "keyboard")
                    .foregroundStyle(mint)
            }
            heading("Launch options")
            options(quick)
            switch s.settings.values["RAYS"] {
            case "compute": options(compute)
            case "1":
                Label("The game's own ray programs, translated to Metal ray queries", systemImage: "checkmark.circle.fill")
                    .foregroundStyle(mint)
                if s.settings.ignoredOverrides.contains(where: { s.settings.extra[$0] != nil }) {
                    Text("Hardware rays ignores conflicting Advanced overrides for tracing and replacement shaders.").foregroundStyle(.secondary)
                }
            case "hybrid": options(hybrid)
            default: EmptyView()
            }
            Toggle("Keep session log in bench-logs", isOn: $s.settings.keepLog).toggleStyle(.switch)
            Text("Changes save automatically for your next start. Default uses WinMac’s scripts and saved game settings.").foregroundStyle(.secondary)
        }
    }

    func path(_ label: String, _ value: String, _ kind: String) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 4) {
                Text(label).bold()
                Text(value.isEmpty ? "None selected" : value).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle).help(value)
            }
            Spacer()
            if kind == "toml" && !value.isEmpty { Button("Clear") { s.settings.profile = "" } }
            Button("Choose…") { s.choose(kind) }
        }
    }

    var system: some View {
        Group {
            SetupGuide(s: s) { page = .session }
            heading("Game files")
            Panel {
                path("Game executable", s.settings.exe, "exe")
                path("Game folder", s.settings.folder, "folder")
                path("Optional title profile", s.settings.profile, "toml")
                Text("Choosing an executable sets the game folder to its parent. For nested executables, choose the game’s root folder separately.").foregroundStyle(.secondary)
            }
            heading("Saves")
            Panel {
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Saves folder").bold()
                        Text(s.savesFolder.path).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle).help(s.savesFolder.path)
                    }
                    Spacer()
                    Button("Show in Finder") {
                        try? fm.createDirectory(at: s.savesFolder, withIntermediateDirectories: true)
                        NSWorkspace.shared.open(s.savesFolder)
                    }
                    if !s.savesDefault { Button("Use default") { s.resetSavesFolder() }.disabled(s.running) }
                    Button("Change…") { s.chooseSavesFolder() }.disabled(s.running)
                }
                Text(s.savesShared
                     ? "Saves, in-game settings and controls, shared by Rosetta 2 and Native ARM64 Wine. Changing the folder copies everything into the new one and leaves the old one as it is; when two copies differ, the newest saves are used and the other copy goes to Backups in the folder."
                     : "WINMAC_DATA_DIR, WINMAC_SAVES_FOLDER=0 or data_dir in winmac.toml keeps saves elsewhere, so this folder is not used.")
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    func openFile(_ name: String) {
        NSWorkspace.shared.open(root.appendingPathComponent(name))
    }

    var session: some View {
        Group {
            Panel {
                HStack {
                    Text(s.status).font(.title3.bold())
                    Spacer()
                    if let log = s.log {
                        Button("Show log in Finder") { NSWorkspace.shared.activateFileViewerSelecting([log]) }
                    }
                }
                Text(s.settingUp ? "Keep WinMac open during setup. When setup completes, return to Play and choose your game." : "Quit from the game menu or close its window. The latest output appears below.").foregroundStyle(.secondary)
                Text(s.output.isEmpty ? "Waiting for output…" : String(s.output.suffix(1600)))
                    .font(.system(.caption, design: .monospaced)).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            if s.profile.isolated {
                Panel { Text("Separate launch profile. Use Play here to keep the wrapper’s Wine environment and permissions.") }
            } else {
                heading("Next launch from the WinMac folder")
                Panel {
                    Text(s.settings.command).font(.system(.callout, design: .monospaced)).textSelection(.enabled)
                    Button(copied ? "Copied" : "Copy command") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(s.settings.command, forType: .string)
                        copied = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copied = false }
                    }.disabled(s.settings.exe.isEmpty)
                }
            }
        }
    }

    var advanced: some View {
        let managed = PadOptions.keys.union(allOptions.map(\.id) + ["WINMAC_GAME_DIR", "WINMAC_TITLE_PROFILE", "WINMAC_GPU", "WINMAC_GAME_EXE"])
        let known = Set(Self.switches).union(s.settings.extra.keys).subtracting(managed)
        let filtered = known.filter { search.isEmpty || $0.localizedCaseInsensitiveContains(search) }.sorted()
        let custom = search.uppercased()
        return Group {
            Text("Extra switches from the launch scripts and guides. Enable a switch to send its value, including an empty value.").foregroundStyle(.secondary)
            HStack {
                TextField("Search switches", text: $search).textFieldStyle(.roundedBorder)
                Button("Tuning guide") { openFile("docs/tuning.md") }
            }
            if filtered.isEmpty {
                if Settings.validCustomKey(custom) && !managed.contains(custom) {
                    Button("Add " + custom) { s.settings.extra[custom] = "" }
                } else {
                    Text("No extra switches found. Use the regular controls for built-in options or type a full WINMAC_ name to add a custom switch.").foregroundStyle(.secondary)
                }
            }
            if s.settings.hardwareRays {
                Text("Hardware rays controls the replacement pack and tracing settings. Conflicting switches are dimmed.").foregroundStyle(mint)
            }
            LazyVStack(spacing: 12) {
                ForEach(filtered, id: \.self) { key in
                    HStack {
                        Toggle(key, isOn: Binding(get: { s.settings.extra[key] != nil }, set: { s.settings.extra[key] = $0 ? "" : nil }))
                            .font(.system(.callout, design: .monospaced))
                        Spacer()
                        TextField("Value", text: Binding(get: { s.settings.extra[key] ?? "" }, set: { s.settings.extra[key] = $0 }))
                            .textFieldStyle(.roundedBorder).frame(width: 155).disabled(s.settings.extra[key] == nil)
                    }.disabled(s.settings.ignoredOverrides.contains(key))
                }
            }
        }
    }

    var support: some View {
        Group {
            heading("First start")
            Panel { Text(shaderAdvice).lineSpacing(3).fixedSize(horizontal: false, vertical: true) }
            heading("Troubleshooting")
            Panel {
                Text("Check System for missing components. For a persistent black window, try disabling Retina resolution under Graphics. Keep a session log on Play to investigate crashes.")
                HStack {
                    Button("Mac guide") { openFile("docs/macos.md") }
                    Button("Tuning guide") { openFile("docs/tuning.md") }
                    Button("View session") { page = .session }
                }
            }
            heading("Community")
            Panel {
                Text("Ask questions, share results and follow development with other players on the WinMac community server on Fluxer.")
                    .fixedSize(horizontal: false, vertical: true)
                Link("Join the community on Fluxer ↗", destination: URL(string: "https://fluxer.gg/z1ZmC3sG")!)
            }
        }
    }
}
