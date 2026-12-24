import Foundation

@main
struct BindingTests {
    static func main() throws {
        let prefix = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: prefix) }
        let root = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        func load() throws -> Bindings {
            try Bindings(root: root, environment: ["WINEPREFIX": prefix.path, "WINMAC_SUPPORT_DIR": prefix.path, "WINMAC_CONFIG": "/nonexistent"])
        }
        // controls.ini is in the saves folder that every Wine runtime shares, unless saves are kept elsewhere.
        precondition(try! load().file.path == prefix.appendingPathComponent("Saves/controls.ini").path)
        let pointer = prefix.appendingPathComponent("saves-folder")
        try FileManager.default.createDirectory(at: prefix, withIntermediateDirectories: true)
        try "/Volumes/Games/WinMac Saves\n".write(to: pointer, atomically: true, encoding: .utf8)
        precondition(try! load().file.path == "/Volumes/Games/WinMac Saves/controls.ini")
        try FileManager.default.removeItem(at: pointer)
        let own = try Bindings(root: root, environment: ["WINEPREFIX": prefix.path, "WINMAC_SAVES_FOLDER": "0"])
        precondition(own.file.path.hasSuffix("drive_c/users/crossover/AppData/Local/winmac/data/controls.ini"))
        var map = try load()
        precondition(map.actions.count > 60 && map.buttons.count == 14)
        precondition(map.actions.allSatisfy(map.valid))
        precondition(map.values["cancel"] == "BACKSPACE" && map.values["reload"] == "CTRL")
        for action in ["drive_gas", "drive_brake", "drive_left", "drive_right"] {
            precondition(map.values[action] == "NONE")
        }
        map.values["shoot_key"] = "F13"
        precondition(!map.valid("shoot_key"))
        map.values["shoot_key"] = "J, MOUSE4"
        map.values["pad_a"] = "B"
        map.values["pad_b"] = "A"
        try map.save()
        let saved = try load()
        precondition(saved.values == map.values)
        let fixture = "; comment\r\nsensitivity = 2\r\nMOVE_UP = R ; kept\r\npad_b = none\r\n"
        try fixture.write(to: map.file, atomically: true, encoding: .utf8)
        do { try map.save(); fatalError("Overwrote external changes") }
        catch CocoaError.fileWriteFileExists {}
        map = try load()
        precondition(map.values["pad_b"] == "NONE")
        map.values["move_up"] = map.defaults["move_up"]
        try map.save()
        let updated = try load()
        // Put back to its default, the line is commented out so a later default reaches it.
        precondition(updated.original == fixture.replacingOccurrences(of: "MOVE_UP = R", with: "; MOVE_UP = R"))
        precondition(updated.values["move_up"] == "W" && updated.customized.isEmpty)

        // A user's own keys are kept over the defaults and reported; Reset keys comments them out only.
        let custom = "sensitivity = 2\njump = X\nlook_behind = n\npad_b = none\naim_key = mouse2\n"
        try custom.write(to: map.file, atomically: true, encoding: .utf8)
        let mine = try load()
        precondition(mine.values["jump"] == "X" && mine.customized == ["jump", "look_behind"])
        try mine.resetKeys()
        let reset = try load()
        precondition(reset.customized.isEmpty && reset.values["pad_b"] == "NONE" && reset.values["jump"] == "B")
        precondition(reset.original == "sensitivity = 2\n; jump = X\n; look_behind = n\npad_b = none\n; aim_key = mouse2\n")
        precondition(!SavesFolder.used(by: ["WINMAC_DATA_DIR": "Z:\\saves"], root: root))
        print("Binding editor tests passed")
    }
}
