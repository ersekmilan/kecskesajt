// swiftc tools/macos/{launcher/Launch,tests/Launcher}.swift -o target/test-launcher && target/test-launcher
import Foundation

#if !BENCH
@main
struct LauncherTests {
    static func speakerGraphics() {
        // The live F10 speaker switch can leave the trial bridge selected
        // after a mute. Neither transition may change the chosen upscaler.
        for choice in [""] + upscaler.choices.map(\.0) {
            var s = Settings()
            if !choice.isEmpty { s.values[upscaler.id] = choice }
            s.selectPad("WINMAC_DUALSENSE", "1")
            let baseline = s.environment
            for enabled in ["1", "0"] {
                s.selectPad("WINMAC_DUALSENSE_CONTROLLER_SPEAKER", enabled)
                let env = s.environment
                precondition(env["BRIDGE_DIR"] == "metal-speaker-trial")
                precondition(env["WINMAC_DUALSENSE_CONTROLLER_SPEAKER"] == enabled)
                for key in [upscaler.id, "WINMAC_FSR4", "WINMAC_FSR4_MODE", "WINMAC_METALFX_FG"] {
                    precondition(env[key] == baseline[key], "\(choice) changed \(key)")
                }
                precondition(env[upscaler.id]?.hasPrefix("fsr4-") != true)
            }
        }
        print("DualSense speaker and graphics independence passed")
    }

    static func controllerHints() {
        var pad = Settings()
        let prefix = PadOptions.prefix
        let prompts = PadOptions.byKey["WINMAC_PROMPTS"]!
        precondition(pad.padDefault(prompts, parent: [:]) == "Default · Keyboard")
        pad.selectPad(prefix, "1")
        precondition(pad.padDefault(prompts, parent: [:]) == "Default · Follow input")
        precondition(pad.padDefault(prompts, parent: [prompts.id: "keyboard"]) == "Inherited · Keyboard")
        precondition(pad.padDefault(prompts, parent: ["WINMAC_HOST_PADS": "0"]) == "Default · Keyboard")
        precondition(pad.padDefault(prompts, parent: ["WINMAC_KEYMAP": "xbox"]) == "Default · Xbox")
        precondition(pad.values[prompts.id] == nil)
        pad.selectPad(prompts.id, "keyboard")
        pad.selectPad(prefix, "0")
        pad.selectPad(prefix, "1")
        precondition(pad.environment[prompts.id] == "keyboard")
        pad.resetPad()
        precondition(pad.padDefault(prompts, parent: [:]) == "Default · Keyboard")
        func reason(_ suffix: String) -> String? {
            pad.padDisabledReason(prefix + suffix, parent: [:])
        }
        for key in PadOptions.keys where key != prefix && key != "WINMAC_PROMPTS" {
            precondition(pad.padDisabledReason(key, parent: [:])?.contains("Native input under Basic") == true, key)
        }
        pad.values["WINMAC_KEYMAP"] = "xbox"
        precondition(pad.padDisabledReason("WINMAC_PROMPTS", parent: [:])?.contains("PC or Legacy") == true)
        pad.values["WINMAC_KEYMAP"] = "pc"
        precondition(pad.padDisabledReason("WINMAC_PROMPTS", parent: [:]) == nil)
        pad.values[prefix] = "1"
        precondition(pad.padDisabledReason(prefix + "_GRIP", parent: ["WINMAC_HOST_PADS": "0"])?.contains("Game controllers") == true)
        pad.values[prefix + "_FEEDBACK"] = "0"
        precondition(reason("_FEEDBACK") == nil)
        for key in PadOptions.keys.subtracting([prefix, prefix + "_FEEDBACK", "WINMAC_PROMPTS"]) {
            precondition(pad.padDisabledReason(key, parent: [:])?.contains("Native feedback") == true, key)
        }
        pad.values[PadOptions.rgb] = "ABCDEF"
        precondition(reason("_LIGHT") == nil && !pad.padActive(PadOptions.rgb, parent: [:]))
        pad.values[prefix + "_FEEDBACK"] = "1"
        for suffix in ["_BRAKE", "_EFFECTS", "_EARLY_BRAKE", "_ADAPTIVE", "_RESISTANCE", "_SPEED_LIMITER"] {
            precondition(reason(suffix)?.contains("Adaptive triggers for driving") == true, suffix)
        }
        pad.values[prefix + "_NOTCH"] = "1"
        precondition(reason("_EARLY_BRAKE")?.contains("Brake resistance and Game effects") == true)
        precondition(reason("_ADAPTIVE")?.contains("Game effects") == true)
        pad.values[prefix + "_EFFECTS"] = "1"
        precondition(reason("_EARLY_BRAKE") == "Turn on Brake resistance above.")
        pad.values[prefix + "_EFFECTS"] = "0"
        pad.values[prefix + "_BRAKE"] = "1"
        precondition(reason("_EARLY_BRAKE") == "Turn on Game effects above.")
        pad.values[prefix + "_EFFECTS"] = "1"
        for suffix in ["_AUDIO_MODE", "_USB_VOLUME", "_USB_DETAIL", "_GAIN", "_SPEAKER"] {
            precondition(reason(suffix)?.contains("USB audio observer") == true, suffix)
        }
        pad.values[prefix + "_AUDIO"] = "1"
        precondition(reason("_SCANNER") == "Turn on Controller speaker under Basic to use the police scanner.")
        precondition(reason("_CONTROLLER_SPEAKER") == nil)
        pad.selectPad(prefix + "_CONTROLLER_SPEAKER", "1")
        for key in PadOptions.keys { precondition(pad.padDisabledReason(key, parent: [:]) == nil, key) }
        pad.values[prefix + "_AUDIO"] = "0"
        precondition(reason("_SCANNER")?.contains("USB audio observer") == true)
        pad.values[prefix + "_AUDIO"] = "1"
        pad.values[prefix + "_SPEAKER"] = "0"
        precondition(reason("_SCANNER")?.contains("USB speaker trial") == true)
        print("DualSense disabled control hints passed")
    }

    static func controller(_ base: Settings, _ repo: URL, _ temp: URL, _ stub: URL,
                           _ run: (Process) throws -> String) throws {
        controllerHints()
        let nativeFSR = Settings.fsrNative
        for supported in [true, false] {
            Settings.fsrNative = supported
            speakerGraphics()
        }
        Settings.fsrNative = nativeFSR
        let prefix = PadOptions.prefix
        var pad = base
        let scoped = temp.appendingPathComponent("Controller test.json")
        let stock = try LaunchProfile()
        precondition(stock.key == "settings" && !stock.isolated)
        precondition((try? LaunchProfile(path: scoped.path)) == nil)
        precondition((try? LaunchProfile(path: "relative.json")) == nil)
        try Data("{}".utf8).write(to: scoped)
        precondition((try? LaunchProfile(path: scoped.path)) == nil)
        precondition(!Settings.validCustomKey("WINMAC_") && !Settings.validCustomKey("WINMAC_A\n"))
        precondition(!Settings.validCustomKey("WINMAC_a") && !Settings.validCustomKey("WINMAC_É"))
        precondition(PadOptions.byKey.count == PadOptions.all.count)
        let basic = [prefix, prefix + "_GRIP", prefix + "_NOTCH", prefix + "_CONTROLLER_SPEAKER"]
        precondition(base.padBasics.map(\.id) == basic)
        let advanced = PadOptions.advanced.flatMap { $0.options.map(\.id) }
        precondition(Set(PadOptions.advanced.map(\.title)).count == PadOptions.advanced.count)
        precondition(PadOptions.advanced.allSatisfy { !$0.options.isEmpty })
        precondition(advanced.contains(prefix + "_SCANNER") && advanced.contains(prefix + "_TRACE"))
        precondition((PadOptions.basics.map(\.id) + advanced).sorted() == PadOptions.all.map(\.id).sorted())
        for opt in PadOptions.all {
            precondition(base.environment[opt.id] == nil && base.extra[opt.id] == nil)
            precondition(!PadOptions.valid(opt.id, "-1"))
            precondition(!PadOptions.valid(opt.id, "999"))
            precondition(!PadOptions.valid(opt.id, "1\n"))
            precondition(base.padDefault(opt, parent: [:]).hasPrefix("Default · "))
            for (value, _) in opt.choices { precondition(PadOptions.valid(opt.id, value)) }
        }
        for (old, expected) in [("switch", "nintendo"), (" Switch ", "nintendo"), ("0", "keyboard"),
                                ("ps5", "playstation"), ("xbox", "xbox")] {
            var legacy = Settings()
            legacy.extra["WINMAC_PROMPTS"] = old
            legacy.migratePad()
            precondition(legacy.padProblem == nil && legacy.extra["WINMAC_PROMPTS"] == nil)
            precondition(legacy.environment["WINMAC_PROMPTS"] == expected)
        }
        pad.extra = ["WINMAC_HOST_PADS": "1", "WINMAC_ONE_PAD": "1", "WINMAC_KEPT_MIPS_MB": "512",
                     prefix: "1", prefix + "_GRIP": "6", prefix + "_FEEDBACK": "1", "WINMAC_PROMPTS": "auto"]
        pad.values["WINMAC_PAD_RUMBLE"] = "0"
        pad.values[prefix + "_GRIP"] = "7"
        pad.migratePad()
        precondition(pad.values[prefix + "_GRIP"] == "7" && pad.extra[prefix] == nil)
        precondition(pad.padActive(prefix + "_GRIP", parent: [:]))
        precondition(!pad.padActive(prefix + "_EARLY_BRAKE", parent: [:]))
        precondition(pad.padActive(prefix + "_GAIN", parent: [prefix + "_AUDIO": "1"]))
        let audioMode = PadOptions.byKey[prefix + "_AUDIO_MODE"]!
        precondition(!pad.padActive(audioMode.id, parent: [:]))
        precondition(pad.padDefault(audioMode, parent: [:]) == "Default · Off")
        precondition(pad.padDefault(audioMode, parent: [prefix + "_AUDIO": "1"]) == "Default · USB playback")
        for suffix in ["_TRACE", "_SPEAKER", "_SPEED_LIMITER", "_AUDIO"] {
            precondition(pad.padDefault(PadOptions.byKey[prefix + suffix]!, parent: [:]) == "Default · Off")
        }
        precondition(pad.padDefault(PadOptions.vibration[0], parent: [prefix + "_GRIP": "3"]) == "Inherited · 3")
        for key in ["_NOTCH", "_BRAKE", "_EFFECTS", "_EARLY_BRAKE", "_SPEED_LIMITER", "_AUDIO", "_MAP", "_TRACE"] {
            pad.values[prefix + key] = "1"
        }
        let volume = PadOptions.byKey[prefix + "_USB_VOLUME"]!
        let detail = PadOptions.byKey[prefix + "_USB_DETAIL"]!
        precondition(pad.padDefault(audioMode, parent: [:]) == "Default · USB playback")
        precondition(pad.padDefault(audioMode, parent: [audioMode.id: "1"]) == "Inherited · Trace only")
        let gain = PadOptions.byKey[prefix + "_GAIN"]!
        precondition(pad.padDefault(gain, parent: [:]) == "Default · 10")
        precondition(pad.padDefault(gain, parent: [gain.id: "2"]) == "Inherited · 2")
        for level in ["0", "2", "6", "10"] {
            var selected = pad
            selected.values[gain.id] = level
            selected.values[detail.id] = "1"
            var restored = stock.restore(try JSONEncoder().encode(selected))
            precondition(restored.environment[gain.id] == level && restored.environment[detail.id] == "1")
            restored.resetPad(to: pad)
            precondition(restored.environment[gain.id] == nil && restored.environment[detail.id] == nil)
            precondition(restored.padDefault(gain, parent: [:]) == "Default · 10")
            precondition(restored.padDefault(detail, parent: [:]) == "Default · Strong")
        }
        precondition(pad.environment[audioMode.id] == nil)
        for choice in ["0", "1", "2"] {
            var selected = pad
            selected.values[audioMode.id] = choice
            let restored = stock.restore(try JSONEncoder().encode(selected))
            precondition(restored.environment[audioMode.id] == choice)
            selected.resetPad(to: pad)
            precondition(selected.environment[audioMode.id] == nil)
            precondition(selected.padDefault(audioMode, parent: [:]) == "Default · USB playback")
        }
        precondition(pad.padDefault(volume, parent: [:]) == "Default · Off")
        precondition(pad.padDefault(detail, parent: [:]) == "Default · Strong")
        precondition(!pad.padBasics.contains { $0.id == volume.id })
        var silent = pad
        silent.values[volume.id] = "1"
        silent.values[prefix + "_AUDIO"] = "0"
        precondition(silent.environment[volume.id] == nil)
        silent.values[prefix + "_AUDIO"] = "1"
        precondition(silent.environment[volume.id] == "1")
        pad.values[prefix + "_AUDIO_MODE"] = "2"
        pad.values[prefix + "_RESISTANCE"] = "20"
        pad.values[prefix + "_LIGHT_MODE"] = "2"
        for bad in ["", "abcdefg", " 00fff", "#11abb", "ＡＢＣＤＥＦ", "1a2b3z"] {
            pad.values[PadOptions.rgb] = bad
            precondition(pad.problem(root: repo) != nil && pad.environment[PadOptions.rgb] == nil)
        }
        pad.values[PadOptions.rgb] = "11aaFF"
        precondition(pad.problem(root: repo) == nil)
        for opt in PadOptions.all {
            for (value, _) in opt.choices {
                var one = pad
                if PadOptions.speaker.contains(where: { $0.id == opt.id }) {
                    one.values[prefix + "_SPEAKER"] = "1"
                }
                one.values[opt.id] = value
                precondition(one.environment[opt.id] == value, opt.id)
            }
        }
        var speaker = pad
        let master = PadOptions.byKey[prefix + "_CONTROLLER_SPEAKER"]!
        let scanner = PadOptions.byKey[prefix + "_SCANNER"]!
        precondition(speaker.padDefault(master, parent: [:]) == "Default · Off")
        precondition(speaker.padDefault(scanner, parent: [:]) == "Default · Off")
        precondition(!speaker.padActive(master.id, parent: [:]))
        // Basic is sufficient on a fresh native pad. It cannot grant a volume
        // change, override a deliberate trace mode, or restore disabled hooks.
        var wired = base
        precondition(wired.padDisabledReason(master.id) != nil)
        wired.selectPad(prefix, "1")
        precondition(wired.padDisabledReason(master.id) == nil)
        wired.selectPad(master.id, "1")
        precondition(wired.environment["BRIDGE_DIR"] == "metal-speaker-trial")
        precondition(wired.environment[prefix + "_AUDIO"] == "1")
        precondition(wired.environment[volume.id] == nil)
        precondition(wired.padDefault(audioMode) == "Default · USB playback")
        precondition(wired.speakerHint.contains("Temporary USB volume"))
        wired.selectPad(audioMode.id, "1")
        wired.selectPad(master.id, "1")
        precondition(wired.environment[audioMode.id] == "1" && wired.speakerHint.contains("Select USB playback"))
        wired.selectPad(audioMode.id, nil)
        wired.selectPad(prefix + "_GAIN", "0")
        precondition(wired.speakerHint.contains("USB strength"))
        wired.selectPad(prefix + "_GAIN", nil)
        wired.selectPad(prefix + "_SPEAKER_LEVEL", "0")
        precondition(wired.speakerHint.contains("Speaker volume"))
        wired.selectPad(prefix + "_AUDIO", "0")
        let held = stock.restore(try JSONEncoder().encode(wired))
        precondition(held.environment["BRIDGE_DIR"] == nil && held.speakerHint.contains("disabled"))
        wired.resetPad()
        precondition(wired.environment["BRIDGE_DIR"] == nil && wired.environment[volume.id] == nil)
        speaker.values[prefix + "_SCANNER"] = "1"
        precondition(speaker.environment[prefix + "_SCANNER"] == nil)
        speaker.values[scanner.id] = nil
        speaker.values[prefix + "_SPEAKER"] = "1"
        let before = speaker.environment
        precondition(speaker.padBasics.map(\.id) == basic + [prefix + "_SPEAKER_LEVEL"])
        precondition(speaker.environment == before)
        precondition(speaker.environment["BRIDGE_DIR"] == "metal-speaker-trial")
        // A fresh speaker profile inherits dispatch without a second selection.
        precondition(speaker.environment[scanner.id] == nil)
        precondition(speaker.padDefault(master, parent: [:]) == "Default · On")
        precondition(speaker.padDefault(scanner, parent: [:]) == "Default · Dispatch")
        precondition(speaker.padDefault(scanner, parent: [scanner.id: "0"]) == "Inherited · Off")
        speaker.values[scanner.id] = "1"
        precondition(speaker.environment[scanner.id] == "1")
        speaker.values[master.id] = "1"
        speaker.values[scanner.id] = "0"
        precondition(speaker.environment[master.id] == "1" && speaker.environment[scanner.id] == "0")
        speaker.values[master.id] = "0"
        for mode in ["2", "3"] {
            speaker.values[scanner.id] = mode
            let restored = try JSONDecoder().decode(Settings.self, from: JSONEncoder().encode(speaker))
            precondition(restored.environment[master.id] == "0" && restored.environment[scanner.id] == mode)
        }
        precondition(!PadOptions.valid(scanner.id, "4") && !PadOptions.valid(master.id, "2"))
        let savedMode = speaker.values[scanner.id]
        speaker.values[prefix + "_AUDIO"] = "0"
        precondition(speaker.padBasics.map(\.id) == basic)
        precondition(speaker.values[scanner.id] == savedMode)
        precondition(speaker.environment[master.id] == nil)
        precondition(speaker.environment["BRIDGE_DIR"] == nil && speaker.environment[prefix + "_SCANNER"] == nil)
        var disabled = pad
        disabled.values[prefix + "_AUDIO"] = "0"
        disabled.values[prefix + "_EFFECTS"] = "0"
        disabled.values[prefix + "_NOTCH"] = "0"
        for part in ["_AUDIO_MODE", "_EARLY_BRAKE", "_SPEED_LIMITER", "_RESISTANCE"] {
            precondition(disabled.environment[prefix + part] == nil)
        }
        disabled.values[prefix + "_FEEDBACK"] = "0"
        precondition(disabled.environment[prefix + "_GRIP"] == nil)
        disabled.values[prefix] = "0"
        precondition(disabled.environment[prefix + "_FEEDBACK"] == nil)
        precondition(disabled.environment["WINMAC_PAD_RUMBLE"] == "0")
        disabled = pad
        disabled.values["WINMAC_HOST_PADS"] = "0"
        precondition(disabled.environment[prefix + "_GRIP"] == nil)
        disabled.values[prefix + "_RESISTANCE"] = "21"
        precondition(disabled.padProblem != nil)
        try JSONEncoder().encode(disabled).write(to: scoped)
        precondition((try? LaunchProfile(path: scoped.path)) == nil)
        try JSONEncoder().encode(pad).write(to: scoped)
        let profile = try LaunchProfile(path: scoped.path)
        precondition(profile.isolated && stock.key != profile.key)
        // The Controls dialog must leave layout selection and Wine routing alone.
        for layout in [nil, "pc", "xbox", "legacy"] as [String?] {
            var controls = base
            controls.values["WINMAC_KEYMAP"] = layout
            controls.values["WINMAC_PAD_RUMBLE"] = "1"
            controls.selectPad(prefix, "1")
            controls.selectPad(prefix + "_GRIP", "8")
            var restored = profile.restore(try JSONEncoder().encode(controls))
            precondition(restored.environment[prefix + "_GRIP"] == "8")
            precondition(restored.values["WINMAC_KEYMAP"] == layout)
            restored.resetPad(to: profile.seed)
            precondition(restored.environment[prefix + "_GRIP"] == "7")
            precondition(restored.values["WINMAC_KEYMAP"] == layout)
            precondition(restored.environment["WINMAC_PAD_RUMBLE"] == "1")
        }
        var saved = profile.restore(nil)
        saved.values[prefix + "_GRIP"] = "2"
        saved.values["WINMAC_DRAW_SCALE"] = "0.7"
        let stored = try JSONEncoder().encode(saved)
        saved = profile.restore(stored)
        precondition(saved.environment[prefix + "_GRIP"] == "2")
        saved.resetPad(to: profile.seed)
        precondition(saved.environment[prefix + "_GRIP"] == "7")
        precondition(saved.environment["WINMAC_DRAW_SCALE"] == "0.7")
        precondition(profile.reset(saved).environment == pad.environment)
        saved.resetPad()
        precondition(saved.environment[prefix] == nil && saved.environment["WINMAC_KEPT_MIPS_MB"] == "512")
        precondition(saved.environment["WINMAC_PAD_RUMBLE"] == "0" && saved.exe == pad.exe)
        let original = try Data(contentsOf: stub)
        defer { try? original.write(to: stub) }
        try """
        #!/bin/bash
        printf '%s\\n' "$WINMAC_DUALSENSE" "$WINMAC_DUALSENSE_EARLY_BRAKE" "$WINMAC_DUALSENSE_RESISTANCE" "$WINMAC_DUALSENSE_SPEED_LIMITER" "$WINMAC_DUALSENSE_AUDIO_MODE" "$WINMAC_DUALSENSE_LIGHT" "$WINMAC_PROMPTS" "$WINMAC_PAD_RUMBLE" "$WINMAC_KEPT_MIPS_MB" "$WINMAC_KEYS" "$WM_LAUNCHER_PRESET"
        """.write(to: stub, atomically: false, encoding: .utf8)
        let actual = try run(pad.process(root: repo))
        precondition(actual == "1\n1\n20\n1\n2\n11aaFF\nauto\n0\n512\n\n\n", actual)
        let copy = Process()
        copy.executableURL = URL(fileURLWithPath: "/bin/bash")
        copy.currentDirectoryURL = repo
        copy.arguments = ["-c", pad.command]
        let pasted = try run(copy)
        precondition(pasted == actual)
        print("DualSense launch options, migration, profile isolation, reset and mock process passed")
    }

    // Build just the DOS, COFF and fixed optional headers for the launcher preflight.
    static func peHeader(machine: UInt16 = 0x8664, magic: UInt16 = 0x020b,
                         offset: UInt32 = 0x80, optionalSize: UInt16 = 112) -> Data {
        let pe = 0x80
        var bytes = Data(repeating: 0, count: pe + 24 + 112)
        func put<T: FixedWidthInteger>(_ value: T, at start: Int) {
            withUnsafeBytes(of: value.littleEndian) {
                bytes.replaceSubrange(start..<(start + $0.count), with: $0)
            }
        }
        bytes.replaceSubrange(0..<2, with: [0x4d, 0x5a])
        put(offset, at: 0x3c)
        bytes.replaceSubrange(pe..<(pe + 4), with: [0x50, 0x45, 0, 0])
        put(machine, at: pe + 4)
        put(optionalSize, at: pe + 20)
        put(magic, at: pe + 24)
        return bytes
    }

    static func main() throws {
        precondition(Settings.validCustomKey("WINMAC_OVERRIDE_2"))
        precondition(!Settings.validCustomKey("WINMAC_BAD; echo"))
        precondition(!Settings.validCustomKey("PATH"))
        let fm = FileManager.default
        let temp = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let repo = temp.appendingPathComponent("Test repo")
        let scripts = repo.appendingPathComponent("tools/macos")
        try fm.createDirectory(at: scripts, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: temp) }
        for file in ["repro-native.sh", "play-main-mac.sh", "rays-compute.sh", "rays.sh"] {
            try fm.copyItem(at: URL(fileURLWithPath: "tools/macos/" + file), to: scripts.appendingPathComponent(file))
        }
        let stub = scripts.appendingPathComponent("winmac.sh")
        try """
        #!/bin/bash
        printf '%s\\n' "$@" "$WINMAC_GAME_DIR" "$WINMAC_KEYS" "$WINMAC_BVH_BRANCH" "$WINMAC_METAL_HITCH_MS"
        """.write(to: stub, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: stub.path)
        let exe = temp.appendingPathComponent("Player's Game.exe")
        try peHeader().write(to: exe)
        var settings = Settings(exe: exe.path, folder: temp.path)
        precondition(settings.environment["WINMAC_PREWARM"] == nil)
        settings.values["WINMAC_PREWARM"] = "only"
        precondition(settings.process(root: repo).environment?["WINMAC_PREWARM"] == "only")
        let recent = settings.process(root: repo, prepareRecent: true)
        precondition(recent.environment?["WINMAC_PREWARM"] == "recent")
        let pipelines = settings.process(root: repo, prewarmMode: "pipelines")
        precondition(pipelines.environment?["WINMAC_PREWARM"] == "pipelines")
        precondition(settings.process(root: repo).environment?["WINMAC_PREWARM"] == "only")
        settings.values["WINMAC_PREWARM"] = "full"
        precondition(settings.process(root: repo).environment?["WINMAC_PREWARM"] == "full")
        settings.values["WINMAC_PREWARM"] = nil
        let aspect = "WINMAC_METAL_ASPECT_16_9"
        precondition(settings.environment[aspect] == nil)
        settings.extra[aspect] = "0"
        settings.migrateAspectRatio()
        precondition(settings.extra[aspect] == nil && settings.values[aspect] == "0")
        precondition(settings.process(root: repo).environment?[aspect] == "0")
        precondition(settings.command.contains("WINMAC_METAL_ASPECT_16_9='0'"))
        settings.values[aspect] = nil
        settings.extra[aspect] = "1"
        settings.migrateAspectRatio()
        precondition(settings.extra[aspect] == nil && settings.environment[aspect] == nil)
        precondition(settings.problem(root: repo) == nil)
        var candidate = settings
        let link = temp.appendingPathComponent("Player's Game Link.EXE")
        try fm.createSymbolicLink(at: link, withDestinationURL: exe)
        candidate.exe = link.path
        precondition(candidate.problem(root: repo) == nil)

        var invalidSignature = peHeader()
        invalidSignature[0x82] = 1
        let malformed = "The selected .exe has a missing or damaged PE header."
        let invalidCases: [(String, Data, String)] = [
            ("PE32", peHeader(machine: 0x014c, magic: 0x010b, optionalSize: 96),
             "This game .exe is 32-bit (PE32)."),
            ("ARM64", peHeader(machine: 0xaa64), "This game .exe uses ARM64."),
            ("unknown machine", peHeader(machine: 0x1234), "This game .exe uses an unsupported CPU architecture"),
            ("empty", Data(), malformed),
            ("non-PE", Data((0..<160).map { UInt8(truncatingIfNeeded: $0 * 73 + 11) }), malformed),
            ("truncated DOS header", Data(peHeader().prefix(63)), malformed),
            ("truncated COFF header", Data(peHeader().prefix(0x80 + 23)), malformed),
            ("truncated optional header", Data(peHeader().dropLast()), malformed),
            ("oversized optional header", peHeader(optionalSize: .max), malformed),
            ("undersized optional header", peHeader(optionalSize: 2), malformed),
            ("unknown optional magic", peHeader(magic: 0), malformed),
            ("overlapping PE offset", peHeader(offset: 63), malformed),
            ("offset past EOF", peHeader(offset: 4096), malformed),
            ("extreme PE offset", peHeader(offset: .max), malformed),
            ("invalid PE signature", invalidSignature, malformed)
        ]
        let invalid = temp.appendingPathComponent("Invalid.exe")
        candidate.exe = invalid.path
        var failures: [String] = []
        for (label, bytes, expected) in invalidCases {
            try bytes.write(to: invalid)
            let problem = candidate.problem(root: repo)
            if problem?.hasPrefix(expected) != true {
                failures.append("\(label) reported \(problem ?? "no error")")
            }
        }
        let fifo = temp.appendingPathComponent("Pipe.exe")
        precondition(mkfifo(fifo.path, 0o600) == 0)
        candidate.exe = fifo.path
        if candidate.problem(root: repo)?.contains("regular file") != true {
            failures.append("named pipe did not report a regular-file error")
        }
        if !failures.isEmpty {
            throw NSError(domain: "Launcher executable preflight", code: 1,
                          userInfo: [NSLocalizedDescriptionKey: failures.joined(separator: "; ")])
        }
        print("Launcher executable preflight passed (2 valid and \(invalidCases.count + 1) rejected)")
        settings.folder = repo.path
        precondition(settings.problem(root: repo) != nil)
        settings.folder = temp.path
        settings.values = ["WINMAC_KEYS": "", "RAYS": "compute", "WINMAC_CONSOLE": "series-x",
                           "WINMAC_BVH_BRANCH": "4", "WINMAC_FIDELITYFX_METALFX": "spatial", "WINMAC_METALFX_FG": "1"]
        settings.keepLog = true
        settings = try JSONDecoder().decode(Settings.self, from: JSONEncoder().encode(settings))
        precondition(settings.environment["WINMAC_METALFX_FG"] == nil)
        func run(_ p: Process) throws -> String {
            let pipe = Pipe()
            p.standardOutput = pipe
            try p.run()
            let output = pipe.fileHandleForReading.readDataToEndOfFile()
            p.waitUntilExit()
            precondition(p.terminationStatus == 0)
            return String(decoding: output, as: UTF8.self)
        }
        var controls = settings
        controls.values["WINMAC_PROMPTS"] = "playstation"
        controls.values["WINMAC_ONE_PAD"] = "1"
        controls.values["WINMAC_KEYMAP"] = "xbox"
        let xbox = controls.process(root: repo).environment!
        precondition(xbox["WINMAC_KEYMAP"] == "xbox")
        precondition(xbox["WINMAC_PROMPTS"] == "xbox" && xbox["WINMAC_ONE_PAD"] == "0")
        controls.values["WINMAC_KEYMAP"] = "pc"
        precondition(controls.environment["WINMAC_PROMPTS"] == "playstation")
        precondition(controls.environment["WINMAC_ONE_PAD"] == "1")
        let setup = repo.appendingPathComponent("setup.sh")
        try """
        [[ -f ./tools/macos/winmac.sh ]] || exit 1
        printf '%s\\n' "$GPTK_DMG" "$WINMAC_SKIP_LAUNCHER_BUILD"
        """.write(to: setup, atomically: true, encoding: .utf8)
        let image = temp.appendingPathComponent("Player's Toolkit.dmg")
        let install = try run(Settings.setupProcess(root: repo, dmg: image))
        precondition(install == "\(image.path)\n1\n", install)
        let actual = try run(settings.process(root: repo))
        let wine = "Z:" + exe.path.replacingOccurrences(of: "/", with: "\\")
        precondition(actual == "run\n--execute\n\(wine)\n--console\nseries-x\n\(settings.environment["WINMAC_GAME_DIR"]!)\n\n4\n100\n", actual)
        let copy = Process()
        copy.currentDirectoryURL = repo
        copy.executableURL = URL(fileURLWithPath: "/bin/bash")
        copy.arguments = ["-c", settings.command]
        let pasted = try run(copy)
        precondition(actual == pasted)
        try controller(settings, repo, temp, stub, run)
        // Old preferences may still select the retired launcher backend.
        var legacy = try JSONSerialization.jsonObject(with: JSONEncoder().encode(settings)) as! [String: Any]
        legacy["metal"] = false
        legacy["extra"] = ["WINMAC_GPU": "d3dmetal"]
        let restored = try JSONDecoder().decode(Settings.self, from: JSONSerialization.data(withJSONObject: legacy))
        precondition(restored.arguments == ["tools/macos/repro-native.sh", exe.path])
        precondition(restored.process(root: repo).environment?["WINMAC_GPU"] == "metal")
        precondition(restored.command.contains("WINMAC_GPU='metal'"))
        precondition(restored.environment["RAYS"] == "compute" && restored.keepLog)
        // Exercise shader discovery with a folder given (WINMAC_SHADERS_DIR) and a stub game.
        let pack = temp.appendingPathComponent("my-shaders", isDirectory: true)
        try fm.createDirectory(at: pack.appendingPathComponent("rt"), withIntermediateDirectories: true)
        let given = ["0873f80dd84a3c5c", "f22a76fcb967ee59", "34fb51b8a0312e82"]
        for hash in given.prefix(2) {
            try "void main() {}".write(to: pack.appendingPathComponent("rt/\(hash).compute.hlsl"), atomically: false, encoding: .utf8)
            try "0 1 8".write(to: pack.appendingPathComponent("rt/\(hash).compute.views"), atomically: false, encoding: .utf8)
        }
        try "void main() {}".write(to: pack.appendingPathComponent("\(given[2]).compute.hlsl"), atomically: false, encoding: .utf8)
        try """
        #!/bin/bash
        printf '%s\\n' "$RAYS" "$RAYS_PLUS" "$WINMAC_METAL_RT" "$WINMAC_RAY_SKIP" "$WINMAC_SHADER_REPLACE"
        """.write(to: stub, atomically: false, encoding: .utf8)
        settings.values["RAYS"] = "1"
        settings.values["RAYS_PLUS"] = "0"
        settings.extra = ["WINMAC_SHADER_REPLACE": "off", "WINMAC_SHADER_REPLACE_DIR": "/missing",
                          "WINMAC_METAL_RT": "0", "WINMAC_RAY_SKIP": "shadow", "WINMAC_SHADERS_DIR": pack.path]
        let hardware = try run(settings.process(root: repo))
        let lines = hardware.components(separatedBy: "\n")
        precondition(Array(lines.prefix(4)) == ["1", "1", "only", "0"])
        precondition(Set(lines[4].components(separatedBy: ",")) == Set(given))
        // With no folder given, hardware rays take no replacement: the title's ray programs trace by translation.
        var bare = settings
        bare.extra["WINMAC_SHADERS_DIR"] = nil
        let alone = try run(bare.process(root: repo)).components(separatedBy: "\n")
        precondition(Array(alone.prefix(5)) == ["1", "1", "only", "0", ""])
        let hardwareCopy = Process()
        hardwareCopy.currentDirectoryURL = repo
        hardwareCopy.executableURL = URL(fileURLWithPath: "/bin/bash")
        hardwareCopy.arguments = ["-c", settings.command]
        hardwareCopy.environment = Settings.baseEnvironment.merging(settings.extra) { _, override in override }
        let copiedHardware = try run(hardwareCopy)
        precondition(copiedHardware == hardware)
        settings.values["RAYS"] = "0"
        precondition(settings.environment["RAYS_PLUS"] == nil)
        precondition(settings.environment["WINMAC_SHADER_REPLACE"] == "off")
        settings.extra = [:]
        let fill = try run(settings.process(root: repo))
        precondition(fill == "0\n\n\nactivate,shadow\n\n")
        settings.values["RAYS"] = "compute"
        let compute = try run(settings.process(root: repo))
        precondition(compute == "compute\n\n\n0\n\n")
        settings = Settings(exe: exe.path, folder: temp.path)
        try """
        #!/bin/bash
        echo "$WINMAC_DRAIN_BEFORE"
        """.write(to: stub, atomically: false, encoding: .utf8)
        for (setting, expected) in [(nil, "4fb41636:cut"), ("1", "4fb41636"), ("0", "4fb41636:cut")] {
            settings.values["WINMAC_WAIT_FOR_CULL"] = setting
            let drain = try run(settings.process(root: repo))
            precondition(drain == expected + "\n")
        }
        settings.values["WINMAC_WAIT_FOR_CULL"] = "1"
        let custom = settings.process(root: repo)
        custom.environment?["WINMAC_DRAIN_BEFORE"] = ""
        let disabled = try run(custom)
        precondition(disabled == "\n")
        settings.values["WINMAC_WAIT_FOR_CULL"] = nil
        try """
        #!/bin/bash
        echo "$WINMAC_UPSCALER_MODE"
        """.write(to: stub, atomically: false, encoding: .utf8)
        let effects = ["WINMAC_DEPTH_OF_FIELD", "WINMAC_DARK_EDGES", "WINMAC_VIGNETTE", "WINMAC_HEAT_HAZE"]
        precondition(screenEffects.map(\.id) == effects)
        var edited = settings
        for key in effects + ["WINMAC_METAL_INIT_PROBE_RAYS"] {
            precondition(edited.environment[key] == nil)
            edited.values[key] = key == "WINMAC_METAL_INIT_PROBE_RAYS" ? "1" : "0"
        }
        let restoredGraphics = try JSONDecoder().decode(Settings.self, from: JSONEncoder().encode(edited))
        precondition(restoredGraphics.environment["WINMAC_METAL_INIT_PROBE_RAYS"] == "1")
        precondition(effects.allSatisfy { restoredGraphics.environment[$0] == "0" })
        let cases: [(String?, String)] = [(nil, "balanced"), ("", "balanced"), ("quality", "quality"), ("62%", "62%")]
        for (inherited, expected) in cases {
            let launch = settings.process(root: repo)
            launch.environment?[renderQuality.id] = inherited
            let mode = try run(launch)
            precondition(mode == expected + "\n")
        }
        // A label keeps the colons after the first one (the 16:10 choice once showed as "10, fills a MacBook screen)").
        let wide = quick.first { $0.id == "WINMAC_OUTPUT" }!.choices.first { $0.0 == "1728x1080" }!
        precondition(wide.1 == "1728 × 1080 (16:10, fills a MacBook screen)")
        // Both 16:10 sizes run on Series S too; the 16:9 sizes above 1920 × 1080 are Series X sizes.
        var sx = Settings(); precondition(sx.supportsOutput("2304x1440") && sx.supportsOutput("1728x1080") && !sx.supportsOutput("2560x1440"))
        sx.values["WINMAC_CONSOLE"] = "series-x"; precondition(sx.supportsOutput("2304x1440") && sx.supportsOutput("2560x1440"))
        let percentages = renderQuality.choices.map(\.0).filter { $0.hasSuffix("%") }
        precondition(percentages == (44...66).reversed().filter { $0 != 58 }.map { "\($0)%" })
        for override in ["quality", "44%", "50%", "57%", "60%", "66%"] {
            settings.values[renderQuality.id] = override
            let explicit = try run(settings.process(root: repo))
            precondition(explicit == override + "\n")
        }
        // FSR 4 is the launcher's own choice and its default: the game gets the temporal path and the FSR 4 switches.
        // Frame generation stays the launcher's own setting.
        try """
        #!/bin/bash
        printf '%s\\n' "$WINMAC_FIDELITYFX_METALFX" "$WINMAC_FSR4" "$WINMAC_FSR4_MODE" "$WINMAC_METALFX_FG"
        """.write(to: stub, atomically: false, encoding: .utf8)
        settings = Settings(exe: exe.path, folder: temp.path)
        settings.values["WINMAC_METALFX_FG"] = "0"
        Settings.fsrNative = true
        // Before macOS 26 there is no frame generation: its setting is neither shown nor passed on.
        Settings.frameGeneration = false
        precondition(settings.active.allSatisfy { !$0.id.hasPrefix("WINMAC_METALFX_FG") })
        precondition(settings.environment["WINMAC_METALFX_FG"] == nil)
        let fsrOlder = try run(settings.process(root: repo))
        precondition(fsrOlder.hasPrefix("temporal\n412\nlite\n"))
        Settings.frameGeneration = true
        precondition(settings.active.contains { $0.id == "WINMAC_METALFX_FG" })
        let fsrDefault = try run(settings.process(root: repo))
        precondition(fsrDefault == "temporal\n412\nlite\n0\n")
        settings.values[upscaler.id] = "fsr4-full-lossy"
        settings = try JSONDecoder().decode(Settings.self, from: JSONEncoder().encode(settings))
        precondition(!settings.command.contains("fsr4-"))
        let fsrLossy = try run(settings.process(root: repo))
        precondition(fsrLossy == "temporal\n412\nfull-lossy\n0\n")
        for choice in upscaler.choices.map(\.0) where choice.hasPrefix("fsr4-") {
            settings.values[upscaler.id] = choice
            precondition(["lite", "lite-pixfix", "full", "full-exact", "full-lossy", "lite-rg", "full-rg"].contains(settings.environment["WINMAC_FSR4_MODE"]!))
        }
        settings.values[upscaler.id] = "temporal"
        precondition(settings.environment["WINMAC_FSR4"] == nil)
        precondition(settings.environment["WINMAC_METALFX_FG"] == "0")
        precondition(settings.active.contains { $0.id == "WINMAC_METALFX_FG" })
        // Without the FSR 4 component the Upscaler menu names what runs.
        precondition(settings.upscalerDefault(fsrInstalled: true) == "FSR 4 Lite (default)")
        precondition(settings.upscalerDefault(fsrInstalled: false) == "MetalFX temporal (default)")
        precondition(settings.upscalerLabel("fsr4-full", "FSR 4.1.1 full model", fsrInstalled: false).hasSuffix("(not installed)"))
        precondition(settings.upscalerLabel("temporal", "MetalFX temporal", fsrInstalled: false) == "MetalFX temporal")
        settings.values[upscaler.id] = "fsr4-full"
        precondition(settings.upscalerHint(fsrInstalled: false).hasPrefix("FSR 4 is not installed"))
        precondition(settings.upscalerHint(fsrInstalled: true) == upscaler.hint)
        // M1 to M4 get the same default once FSR 4 is installed, and are told that it costs more there. A saved
        // choice is kept, and MetalFX temporal is still on the menu.
        precondition(!settings.upscalerChoices.contains { $0.0 == "fsr4-lite" })
        Settings.fsrNative = false
        settings.values[upscaler.id] = nil
        precondition(settings.fsrMode == "lite" && settings.environment["WINMAC_FSR4"] == "412")
        precondition(settings.environment[upscaler.id] == "temporal" && settings.environment["WINMAC_METALFX_FG"] == "0")
        precondition(settings.upscalerDefault(fsrInstalled: true) == "FSR 4 Lite (default)")
        precondition(settings.upscalerDefault(fsrInstalled: false) == "MetalFX temporal (default)")
        precondition(!settings.upscalerChoices.contains { $0.0 == "fsr4-lite" })
        precondition(settings.upscalerChoices.contains { $0.0 == "temporal" })
        precondition(settings.upscalerLabel("fsr4-full", "FSR 4.1.1 full model", fsrInstalled: true) == "FSR 4.1.1 full model")
        precondition(settings.upscalerLabel("fsr4-full", "FSR 4.1.1 full model", fsrInstalled: false) == "FSR 4.1.1 full model (not installed)")
        precondition(settings.upscalerLabel("temporal", "MetalFX temporal", fsrInstalled: true) == "MetalFX temporal")
        precondition(settings.upscalerHint(fsrInstalled: true) == upscaler.hint + Settings.fsrSlowerHint)
        let fsrOlderMac = try run(settings.process(root: repo))
        precondition(fsrOlderMac == "temporal\n412\nlite\n0\n")
        settings.values[upscaler.id] = "temporal"
        precondition(settings.fsrMode == nil && settings.environment["WINMAC_FSR4"] == nil)
        Settings.fsrNative = true
        // The System page's optional FSR 4 step: installed means the bridge and the runtime folder, and the
        // install runs the checkout's own script from its folder (a path with a space and a quote here).
        let runtime = temp.appendingPathComponent("fsr runtime")
        precondition(!Settings.fsrInstalled(root: repo, runtime: runtime))
        for part in ["x86_64-windows/winmac_metal.dll", "x86_64-unix/winmac_metal.so"] {
            let file = repo.appendingPathComponent("target/metal-fsr4/" + part)
            try fm.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data().write(to: file)
        }
        precondition(!Settings.fsrInstalled(root: repo, runtime: runtime))
        try fm.createDirectory(at: runtime.appendingPathComponent("build/fsr412_native_1080"), withIntermediateDirectories: true)
        precondition(Settings.fsrInstalled(root: repo, runtime: runtime))
        // install.sh notes the runtime folder it used beside the bridge. Without the note it is the port's folder.
        precondition(Settings.fsrRuntime(root: repo).path.hasSuffix("/Library/Application Support/fsr4-native-macos"))
        try (runtime.path + "\n").write(to: repo.appendingPathComponent("target/metal-fsr4/fsr4-root"), atomically: true, encoding: .utf8)
        precondition(Settings.fsrRuntime(root: repo).path == runtime.path)
        precondition(Settings.fsrInstalled(root: repo))
        try fm.removeItem(at: runtime.appendingPathComponent("build"))
        precondition(!Settings.fsrInstalled(root: repo))
        try fm.createDirectory(at: runtime.appendingPathComponent("build/fsr412_native_1080"), withIntermediateDirectories: true)
        // The reduced-grid choices need the port's v4.7 release: an install of v3.2 lists them as needing a reinstall.
        precondition(!Settings.fsrReducedGrid(root: repo))
        precondition(settings.upscalerLabel("fsr4-lite-rg", "FSR 4 Lite, reduced grid", fsrInstalled: true, reducedGrid: false).hasSuffix("(reinstall FSR 4)"))
        precondition(settings.upscalerLabel("fsr4-full", "FSR 4.1.1 full model", fsrInstalled: true, reducedGrid: false) == "FSR 4.1.1 full model")
        precondition(settings.upscalerLabel("fsr4-lite-rg", "FSR 4 Lite, reduced grid", fsrInstalled: false, reducedGrid: false).hasSuffix("(not installed)"))
        let grid = runtime.appendingPathComponent("src/fsr41x/fsr41x_reduced_grid.h")
        try fm.createDirectory(at: grid.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data().write(to: grid)
        precondition(Settings.fsrReducedGrid(root: repo))
        precondition(settings.upscalerLabel("fsr4-lite-rg", "FSR 4 Lite, reduced grid", fsrInstalled: true) == "FSR 4 Lite, reduced grid")
        // A bridge older than its source does not count.
        for source in ["macos/metal-bridge.sh", "metal/bridge/dualsense.m", "metal/bridge/dualsense-usb.h",
                       "metal/frame-replay/frame-capture.h", "metal/fg-projection/projected.h",
                       "metal/bridge/test-dualsense.m"] {
            let bridgeSource = repo.appendingPathComponent("tools/" + source)
            try fm.createDirectory(at: bridgeSource.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data().write(to: bridgeSource)
            try fm.setAttributes([.modificationDate: Date().addingTimeInterval(60)], ofItemAtPath: bridgeSource.path)
            precondition(Settings.fsrInstalled(root: repo, runtime: runtime) == source.hasSuffix("test-dualsense.m"))
            try fm.removeItem(at: bridgeSource)
        }
        try fm.createDirectory(at: scripts.appendingPathComponent("fsr4"), withIntermediateDirectories: true)
        try """
        [ -f ./setup.sh ] || exit 1
        printf '%s\\n' "$0" "${WINMAC_FSR4_ROOT-unset}"
        """.write(to: scripts.appendingPathComponent("fsr4/install.sh"), atomically: true, encoding: .utf8)
        let fsrInstall = try run(Settings.fsrProcess(root: repo))
        precondition(fsrInstall == "\(scripts.path)/fsr4/install.sh\nunset\n", fsrInstall)
        // Optional Native ARM64 Wine runtime (macOS 27+): hidden and ignored on older macOS,
        // Rosetta 2 stays the default on macOS 27+, and selecting CrossArch or FEX translates
        // into WINMAC_WINE_ARM64 + WINMAC_ARM64_TRANSLATOR while preserving FSR 4 support.
        settings = Settings(exe: exe.path, folder: temp.path)
        Settings.arm64Supported = false
        settings.values[wineRuntime.id] = "arm64-crossarch"
        precondition(!settings.active.contains { $0.id == wineRuntime.id })
        precondition(!settings.wineArm64 && settings.arm64Translator == nil)
        precondition(settings.environment["WINMAC_WINE_ARM64"] == nil)
        precondition(settings.environment[wineRuntime.id] == nil)

        Settings.arm64Supported = true
        Settings.fsrNative = true
        precondition(settings.active.contains { $0.id == wineRuntime.id })
        precondition(settings.wineArm64 && settings.arm64Translator == "crossarch")
        precondition(settings.environment["WINMAC_WINE_ARM64"] == "1")
        precondition(settings.environment["WINMAC_ARM64_TRANSLATOR"] == "crossarch")
        precondition(settings.environment[wineRuntime.id] == nil)
        precondition(settings.environment["WINMAC_FSR4"] == "412" && settings.environment["WINMAC_FSR4_MODE"] == "lite")
        precondition(settings.environment[upscaler.id] == "temporal")
        precondition(settings.upscalerDefault(fsrInstalled: true) == "FSR 4 Lite (default)")

        settings.values[wineRuntime.id] = "arm64-fex"
        precondition(settings.arm64Translator == "fex")
        precondition(settings.environment["WINMAC_WINE_ARM64"] == "1")
        precondition(settings.environment["WINMAC_ARM64_TRANSLATOR"] == "fex")

        settings.values[wineRuntime.id] = nil
        precondition(!settings.wineArm64 && settings.environment["WINMAC_WINE_ARM64"] == nil)
        precondition(settings.runtimeLabel("arm64-crossarch", "Native ARM64 (CrossArch)", arm64Installed: false, crossArch: false).hasSuffix("(not installed)"))
        precondition(settings.runtimeLabel("arm64-crossarch", "Native ARM64 (CrossArch)", arm64Installed: true, crossArch: false).hasSuffix("(not installed)"))
        precondition(settings.runtimeLabel("arm64-crossarch", "Native ARM64 (CrossArch)", arm64Installed: true, crossArch: true) == "Native ARM64 (CrossArch)")
        precondition(settings.runtimeLabel("arm64-fex", "Native ARM64 (FEX)", arm64Installed: true, crossArch: false) == "Native ARM64 (FEX)")
        precondition(settings.runtimeHint(arm64Installed: false, crossArch: false).contains("System → Native ARM64 Wine"))
        precondition(settings.runtimeHint(arm64Installed: true, crossArch: false).contains("FEX-darwin"))
        precondition(settings.runtimeHint(arm64Installed: true, crossArch: true).contains("CrossArchitecture.framework"))
        precondition(settings.runtimeHint(arm64Installed: true, crossArch: true, outdated: true).contains("out of date"))
        precondition(!settings.runtimeHint(arm64Installed: false, crossArch: false, outdated: true).contains("out of date"))

        // Detection of installed ARM64 Wine, CrossArchitecture.framework, stale bridge, and setup process env.
        let arm64Cache = temp.appendingPathComponent("arm64-cache")
        let fakeMsc = temp.appendingPathComponent("libmetalirconverter.dylib")
        precondition(!Settings.arm64Installed(root: repo, cache: arm64Cache, msc: fakeMsc))
        try Data().write(to: fakeMsc)
        let arm64Wine = arm64Cache.appendingPathComponent("target/wine-arm64")
        for exeRel in ["bin/wine", "lib/wine/aarch64-unix/wine.app/Contents/MacOS/wine"] {
            let f = arm64Wine.appendingPathComponent(exeRel)
            try fm.createDirectory(at: f.deletingLastPathComponent(), withIntermediateDirectories: true)
            try "#!/bin/sh\n".write(to: f, atomically: true, encoding: .utf8)
            try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: f.path)
        }
        precondition(!Settings.arm64Installed(root: repo, cache: arm64Cache, msc: fakeMsc))
        for part in ["aarch64-windows/winmac_metal.dll", "aarch64-unix/winmac_metal.so"] {
            let f = repo.appendingPathComponent("target/metal-arm64/" + part)
            try fm.createDirectory(at: f.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data().write(to: f)
        }
        precondition(Settings.arm64Installed(root: repo, cache: arm64Cache, msc: fakeMsc))
        precondition(!Settings.arm64CrossArchInstalled(root: repo, cache: arm64Cache))
        try fm.createDirectory(at: arm64Wine.appendingPathComponent("lib/external/CrossArchitecture.framework"), withIntermediateDirectories: true)
        for part in ["lib/wine/aarch64-unix/libcrossarchitecture.so", "lib/wine/aarch64-windows/libcrossarchitecture.dll"] {
            let f = arm64Wine.appendingPathComponent(part)
            try fm.createDirectory(at: f.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data().write(to: f)
        }
        precondition(Settings.arm64CrossArchInstalled(root: repo, cache: arm64Cache))
        // A Wine from before the sound fix is told by its driver; with no driver to look at, nothing is said.
        let soundDriver = arm64Wine.appendingPathComponent("lib/wine/aarch64-unix/winecoreaudio.so")
        precondition(!Settings.arm64WineOutdated(root: repo, cache: arm64Cache))
        try Data("\0WINMAC_AUDIO_CUSHION_MS\0".utf8).write(to: soundDriver)
        precondition(Settings.arm64WineOutdated(root: repo, cache: arm64Cache))
        try Data("\0WINMAC_AUDIO_CUSHION_MS\0WINMAC_AUDIO_LEVEL\0".utf8).write(to: soundDriver)
        precondition(!Settings.arm64WineOutdated(root: repo, cache: arm64Cache))
        let bridgeSource = scripts.appendingPathComponent("metal-bridge.sh")
        try Data().write(to: bridgeSource)
        try fm.setAttributes([.modificationDate: Date().addingTimeInterval(60)], ofItemAtPath: bridgeSource.path)
        precondition(!Settings.arm64Installed(root: repo, cache: arm64Cache, msc: fakeMsc))
        try fm.removeItem(at: bridgeSource)

        // Native ARM64 FSR 4 bridge detection (target/metal-arm64-fsr4).
        precondition(!Settings.fsrInstalled(root: repo, runtime: runtime, arm64: true))
        for part in ["aarch64-windows/winmac_metal.dll", "aarch64-unix/winmac_metal.so"] {
            let f = repo.appendingPathComponent("target/metal-arm64-fsr4/" + part)
            try fm.createDirectory(at: f.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data().write(to: f)
        }
        precondition(Settings.fsrInstalled(root: repo, runtime: runtime, arm64: true))
        try Data().write(to: bridgeSource)
        try fm.setAttributes([.modificationDate: Date().addingTimeInterval(60)], ofItemAtPath: bridgeSource.path)
        precondition(!Settings.fsrInstalled(root: repo, runtime: runtime, arm64: true))
        try fm.removeItem(at: bridgeSource)

        let arm64Setup = scripts.appendingPathComponent("setup-arm64.sh")
        try """
        [[ -f ./setup.sh ]] || exit 1
        printf '%s\\n' "${GPTK_DMG-unset}" "${WINE_SIGNED_LOADER-unset}" "${WINE_PROVISIONING_PROFILE-unset}"
        """.write(to: arm64Setup, atomically: true, encoding: .utf8)
        let fakeLoader = temp.appendingPathComponent("wine.app")
        let fakeProf = temp.appendingPathComponent("test.provisionprofile")
        let arm64Run = try run(Settings.arm64SetupProcess(root: repo, dmg: image, signedLoader: fakeLoader, profile: fakeProf))
        precondition(arm64Run == "\(image.path)\n\(fakeLoader.path)\n\(fakeProf.path)\n", arm64Run)

        let checkScript = scripts.appendingPathComponent("build-wine-arm64.sh")
        try """
        if [[ "${1:-}" == "--check-loader" && "$(basename "${2:-}")" == "good-wine.app" ]]; then
            echo "valid signed ARM64 wine.app loader: $2"
            exit 0
        fi
        echo "wine.app was linked against macOS SDK 12.0 (< 13.0): ${2:-}" >&2
        exit 1
        """.write(to: checkScript, atomically: true, encoding: .utf8)
        let goodLoader = temp.appendingPathComponent("good-wine.app")
        let badLoader = temp.appendingPathComponent("bad-wine.app")
        precondition(Settings.arm64LoaderProblem(root: repo, loader: goodLoader) == nil)
        let badProblem = Settings.arm64LoaderProblem(root: repo, loader: badLoader)
        precondition(badProblem?.contains("macOS SDK 12.0 (< 13.0)") == true, badProblem ?? "nil")
        print("Launcher tests passed with \(given.count) replacements of a folder given")
    }
}

#else
// Pure settings benchmark. No UserDefaults, application or child processes.

@main
struct LauncherBench {
    static func main() throws {
        var s = Settings()
        s.values = ["WINMAC_KEYS": "", "WINMAC_METALFX_FG": "1", "WINMAC_DUALSENSE": "1",
                    "WINMAC_DUALSENSE_AUDIO": "1", "WINMAC_DUALSENSE_FEEDBACK": "1"]
        s.extra = ["WINMAC_LOG": "info", "WINMAC_HOST_KEYS": "1"]
        let data = try JSONEncoder().encode(s)
        func measure(_ name: String, _ count: Int, _ work: () throws -> Int) rethrows {
            var sum = 0
            let start = DispatchTime.now().uptimeNanoseconds
            for _ in 0..<count { sum &+= try work() }
            let elapsed = DispatchTime.now().uptimeNanoseconds - start
            print(name, Double(elapsed) / Double(count), sum)
        }
        try measure("restore", 3000) {
            var restored = try JSONDecoder().decode(Settings.self, from: data)
            restored.migrateAspectRatio()
            return restored.values.count
        }
        try measure("save", 3000) { try JSONEncoder().encode(s).count }
        measure("active", 10000) { s.active.count }
        measure("environment", 3000) { s.environment.count }
        measure("command", 1000) { s.command.utf8.count }
        let cwd = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        measure("process", 1000) { s.process(root: cwd).environment?.count ?? 0 }
    }
}
#endif
