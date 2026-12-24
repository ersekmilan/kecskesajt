import Foundation

/// The saves folder of tools/macos/saves-folder.sh: saves, F10 settings and controls.ini in one folder outside every
/// Wine prefix, so Rosetta 2 and native ARM64 Wine share them. winmac.sh points the game at it.
enum SavesFolder {
    static func support(_ environment: [String: String] = [:]) -> URL {
        environment["WINMAC_SUPPORT_DIR"].map { URL(fileURLWithPath: $0) }
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support/WinMac")
    }

    static func defaultFolder(environment: [String: String] = [:]) -> URL {
        support(environment).appendingPathComponent("Saves")
    }

    static func current(environment: [String: String] = [:]) -> URL {
        let pointer = support(environment).appendingPathComponent("saves-folder")
        if let line = (try? String(contentsOf: pointer, encoding: .utf8))?.split(separator: "\n").first, line.hasPrefix("/") {
            return URL(fileURLWithPath: String(line))
        }
        return defaultFolder(environment: environment)
    }

    /// Whether winmac.sh uses the folder: WINMAC_SAVES_FOLDER=0, WINMAC_DATA_DIR or data_dir in winmac.toml opt out.
    static func used(by environment: [String: String], root: URL) -> Bool {
        if environment["WINMAC_SAVES_FOLDER"] == "0" || !(environment["WINMAC_DATA_DIR"] ?? "").isEmpty { return false }
        let config = environment["WINMAC_CONFIG"].map { URL(fileURLWithPath: $0) } ?? root.appendingPathComponent("winmac.toml")
        let text = (try? String(contentsOf: config, encoding: .utf8)) ?? ""
        return !text.components(separatedBy: .newlines).contains {
            let line = $0.trimmingCharacters(in: .whitespaces)
            return line.hasPrefix("data_dir") && line.dropFirst(8).trimmingCharacters(in: .whitespaces).hasPrefix("=")
        }
    }

    /// Runs tools/macos/saves-folder.sh (prepare, set <folder> or reset). Returns its message when it fails.
    @discardableResult
    static func run(root: URL, _ arguments: [String], environment: [String: String]? = nil) -> String? {
        let p = Process()
        let err = Pipe()
        p.currentDirectoryURL = root
        p.executableURL = URL(fileURLWithPath: "/bin/sh")
        p.arguments = [root.appendingPathComponent("tools/macos/saves-folder.sh").path] + arguments
        if let environment { p.environment = environment }
        p.standardOutput = FileHandle.nullDevice
        p.standardError = err
        do { try p.run() } catch { return error.localizedDescription }
        let data = err.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        guard p.terminationStatus != 0 else { return nil }
        let message = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        return message.isEmpty ? "The saves folder could not be changed (exit \(p.terminationStatus))." : message
    }
}

struct Bindings {
    let file: URL
    let actions: [String]
    let defaults: [String: String]
    let original: String
    let saved: [String: String]
    var values: [String: String]

    static func entry(_ line: String) -> (String, String)? {
        let parts = line.prefix { $0 != ";" }.split(separator: "=", maxSplits: 1)
        guard parts.count == 2 else { return nil }
        return (parts[0].trimmingCharacters(in: .whitespaces).lowercased(),
                parts[1].trimmingCharacters(in: .whitespaces).uppercased())
    }

    static func read(_ file: URL) throws -> String {
        do { return try String(contentsOf: file, encoding: .utf8) }
        catch CocoaError.fileReadNoSuchFile { return "" }
    }

    init(root: URL, environment: [String: String]) throws {
        let prefix = environment["WINEPREFIX"].map { URL(fileURLWithPath: $0) }
            ?? root.appendingPathComponent("target/wineprefix-play")
        if let custom = environment["WINMAC_CONTROLS_FILE"] {
            let path = custom.replacingOccurrences(of: "\\", with: "/")
            if path.lowercased().hasPrefix("z:/") {
                file = URL(fileURLWithPath: String(path.dropFirst(2)))
            } else if path.lowercased().hasPrefix("c:/") {
                file = prefix.appendingPathComponent("drive_c/" + path.dropFirst(3))
            } else if path.hasPrefix("/") {
                file = URL(fileURLWithPath: path)
            } else {
                throw CocoaError(.fileReadUnsupportedScheme)
            }
        } else if SavesFolder.used(by: environment, root: root) {
            file = SavesFolder.current(environment: environment).appendingPathComponent("controls.ini")
        } else {
            file = prefix.appendingPathComponent("drive_c/users/crossover/AppData/Local/winmac/data/controls.ini")
        }
        let source = root.appendingPathComponent("crates/winmac-hle/src/modules/controls-defaults.txt")
        let entries = try String(contentsOf: source, encoding: .utf8).components(separatedBy: .newlines).compactMap(Self.entry)
        actions = entries.map { $0.0 }
        defaults = Dictionary(uniqueKeysWithValues: entries)
        original = try Self.read(file)
        var current = defaults
        for (key, value) in original.components(separatedBy: .newlines).compactMap(Self.entry)
            where current[key] != nil && !value.isEmpty {
            current[key] = value
        }
        saved = current
        values = current
    }

    static let keys: Set<String> = {
        var names = "BACKSPACE TAB ENTER SHIFT CTRL ALT CAPSLOCK ESC SPACE PAGEUP PAGEDOWN END HOME LEFT UP RIGHT DOWN INSERT DELETE LSHIFT RSHIFT LCTRL RCTRL LALT RALT NUMMULTIPLY NUMADD NUMSUBTRACT NUMDECIMAL NUMDIVIDE"
            .components(separatedBy: " ")
        names += (0...9).map { "NUM\($0)" }
        names += (1...5).map { "MOUSE\($0)" }
        names += (1...12).map { "F\($0)" }
        names += "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".map(String.init)
        return Set(names)
    }()

    var buttons: [String] { actions.filter { $0.hasPrefix("pad_") }.compactMap { defaults[$0] } }
    var changed: [String] { actions.filter { values[$0] != saved[$0] } }
    /// Keyboard and mouse actions the file binds to something other than today's default. A later release's new
    /// defaults never replace these; the launcher offers to reset them instead.
    var customized: [String] { actions.filter { !$0.hasPrefix("pad_") && !Self.same(saved[$0], defaults[$0]) } }

    static func same(_ a: String?, _ b: String?) -> Bool {
        let keys = { (v: String?) in (v ?? "").uppercased().components(separatedBy: ",").map { $0.trimmingCharacters(in: .whitespaces) } }
        return keys(a) == keys(b)
    }

    func valid(_ action: String) -> Bool {
        let value = (values[action] ?? "").trimmingCharacters(in: .whitespaces).uppercased()
        if value == "NONE" { return true }
        if action.hasPrefix("pad_") { return buttons.contains(value) }
        return value.components(separatedBy: ",").allSatisfy { Self.keys.contains($0.trimmingCharacters(in: .whitespaces)) }
    }

    func save() throws {
        guard changed.allSatisfy(valid) else { throw CocoaError(.fileWriteInvalidFileName) }
        guard try Self.read(file) == original else { throw CocoaError(.fileWriteFileExists) }
        // Preserve comments, tuning options and any bindings we didn't edit.
        let newline = original.contains("\r\n") ? "\r\n" : "\n"
        var lines = original.components(separatedBy: newline)
        for key in changed {
            // A binding put back to its default is written commented out, so later defaults reach it.
            let value = values[key]!.trimmingCharacters(in: .whitespaces).uppercased()
            let isDefault = Self.same(value, defaults[key])
            let line = key + " = " + value
            if isDefault {
                // Every line for it, or an earlier one would take over.
                for index in lines.indices where Self.entry(lines[index])?.0 == key { lines[index] = "; " + lines[index] }
            } else if let index = lines.lastIndex(where: { Self.entry($0)?.0 == key }) {
                let comment = lines[index].firstIndex(of: ";").map { " " + lines[index][$0...] } ?? ""
                lines[index] = line + comment
            } else {
                lines.insert(line, at: lines.last == "" ? lines.count - 1 : lines.count)
            }
        }
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try lines.joined(separator: newline).write(to: file, atomically: true, encoding: .utf8)
    }

    /// Comments out every keyboard and mouse binding in the file, so each key follows the current default.
    /// Options (sensitivity and the rest) and controller mappings stay as they are.
    func resetKeys() throws {
        guard try Self.read(file) == original else { throw CocoaError(.fileWriteFileExists) }
        guard !original.isEmpty else { return }
        let newline = original.contains("\r\n") ? "\r\n" : "\n"
        let lines = original.components(separatedBy: newline).map { line in
            guard let key = Self.entry(line)?.0, !key.hasPrefix("pad_"), defaults[key] != nil else { return line }
            return "; " + line
        }
        try lines.joined(separator: newline).write(to: file, atomically: true, encoding: .utf8)
    }
}
