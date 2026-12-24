import Foundation

// Community configs: launch settings that players share, with the Mac they measured them on. The list lives on
// the community server (tools/community); the built-in sets below are shown when it cannot be reached.

// MARK: - Hardware

/// The Mac the launcher runs on, used to match community configs.
enum MacHardware {
    /// The full chip name macOS reports, e.g. "Apple M1 Max".
    static let chip: String = {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/sbin/sysctl")
        process.arguments = ["-n", "machdep.cpu.brand_string"]
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return "" }
        process.waitUntilExit()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        return String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    }()

    /// The chip name without the "Apple " prefix, e.g. "M1 Max".
    static var chipName: String { chip.replacingOccurrences(of: "Apple ", with: "") }

    /// Apple GPU family number: M1 = 7, M2 = 8, M3/M4 = 9, M5 and later = 10.
    static func family(of chip: String) -> Int? {
        guard let range = chip.range(of: #"M[0-9]+"#, options: .regularExpression),
              let n = Int(chip[range].dropFirst()) else { return nil }
        return n == 1 ? 7 : n == 2 ? 8 : n <= 4 ? 9 : 10
    }

    static var familyNumber: Int? { family(of: chipName) }

    /// Installed memory in whole gigabytes, matching what the Play page shows.
    static var ramGB: Int { Int(ProcessInfo.processInfo.physicalMemory >> 30) }

    static var macOS: String {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        return "\(v.majorVersion).\(v.minorVersion)"
    }

    static var hardware: CommunityConfig.Hardware {
        .init(chip: chipName.isEmpty ? nil : chipName, family: familyNumber, ramGB: ramGB, macos: macOS)
    }
}

// MARK: - Config

struct CommunityConfig: Codable, Identifiable, Equatable {
    struct Hardware: Codable, Equatable {
        var chip: String?
        var family: Int?
        var ramGB: Int?
        var macos: String?
    }

    var id: String
    var name: String
    var author: String = ""
    var note: String = ""
    var hardware: Hardware
    var fps: Double?
    var switches: [String: String]
    var prefers: Int = 0
    var verified: Bool = false
    var createdAt: String = ""
    var preferred: Bool = false
    var mine: Bool = false

    var line: String { SwitchLine.format(switches) }
    var chipTag: String { hardware.chip ?? "All Macs" }
    var ramTag: String { hardware.ramGB.map { "\($0) GB" } ?? "Any RAM" }

    var created: Date? {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f.date(from: createdAt) ?? ISO8601DateFormatter().date(from: createdAt)
    }

    /// Shared in the last three days: the suggestions change often, so recent ones are marked.
    func isNew(now: Date = Date()) -> Bool {
        created.map { now.timeIntervalSince($0) < 3 * 86400 } ?? false
    }

    /// How well the config fits a Mac, the same order as the server's "match" sort.
    func matchScore(chip: String, family: Int?, ram: Int) -> Int {
        let chipScore: Int
        if let c = hardware.chip { chipScore = c == chip ? 8 : (hardware.family != nil && hardware.family == family ? 4 : 0) }
        else { chipScore = 2 }
        let ramScore = hardware.ramGB.map { $0 == ram ? 3 : 0 } ?? 1
        return chipScore + ramScore
    }

    /// Whether the config was measured on this kind of Mac: same GPU family (or any Mac) and same memory (or any).
    func fits(family: Int?, ram: Int) -> Bool {
        (hardware.family == nil || hardware.family == family) && (hardware.ramGB == nil || hardware.ramGB == ram)
    }

    private enum CodingKeys: String, CodingKey {
        case id, name, author, note, hardware, fps, switches, prefers, verified, createdAt, preferred, mine
    }

    init(id: String, name: String, author: String = "", note: String = "", hardware: Hardware, fps: Double? = nil,
         switches: [String: String], prefers: Int = 0, verified: Bool = false, createdAt: String = "") {
        self.id = id; self.name = name; self.author = author; self.note = note; self.hardware = hardware
        self.fps = fps; self.switches = switches; self.prefers = prefers; self.verified = verified; self.createdAt = createdAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        author = try c.decodeIfPresent(String.self, forKey: .author) ?? ""
        note = try c.decodeIfPresent(String.self, forKey: .note) ?? ""
        hardware = try c.decodeIfPresent(Hardware.self, forKey: .hardware) ?? Hardware()
        fps = try c.decodeIfPresent(Double.self, forKey: .fps)
        switches = try c.decode([String: String].self, forKey: .switches)
        prefers = try c.decodeIfPresent(Int.self, forKey: .prefers) ?? 0
        verified = try c.decodeIfPresent(Bool.self, forKey: .verified) ?? false
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
        preferred = try c.decodeIfPresent(Bool.self, forKey: .preferred) ?? false
        mine = try c.decodeIfPresent(Bool.self, forKey: .mine) ?? false
    }
}

// MARK: - The KEY='value' line

/// The one-line form players paste in front of a launch script, and paste back into the launcher.
enum SwitchLine {
    static func validKey(_ key: String) -> Bool {
        key == "RAYS" || key == "RAYS_PLUS" || key == "WINEMSYNC" || Settings.validCustomKey(key)
    }

    /// Values the community server accepts: safe to paste into a shell without quoting problems.
    static func safeValue(_ value: String) -> Bool {
        value.count <= 64 && value.unicodeScalars.allSatisfy {
            CharacterSet.alphanumerics.contains($0) && $0.isASCII || "._%:,+-".unicodeScalars.contains($0)
        }
    }

    static func format(_ switches: [String: String]) -> String {
        switches.keys.sorted().map { "\($0)='\(switches[$0]!)'" }.joined(separator: " ")
    }

    /// Reads KEY='value', KEY="value" and KEY=value pairs separated by spaces or new lines, with or without
    /// `export`. Anything else, such as the launch script's path after the switches, is ignored.
    static func parse(_ text: String) -> [String: String] {
        var result: [String: String] = [:]
        var i = text.startIndex
        func skipSpace() { while i < text.endIndex, text[i].isWhitespace || text[i] == ";" || text[i] == "\\" { i = text.index(after: i) } }
        while i < text.endIndex {
            skipSpace()
            guard i < text.endIndex else { break }
            var word = ""
            var key: String?
            var value = ""
            while i < text.endIndex, !text[i].isWhitespace, text[i] != ";" {
                let ch = text[i]
                if key == nil, ch == "=" {
                    key = word
                    i = text.index(after: i)
                    continue
                }
                if key != nil, ch == "'" || ch == "\"" {
                    let quote = ch
                    i = text.index(after: i)
                    while i < text.endIndex, text[i] != quote { value.append(text[i]); i = text.index(after: i) }
                    if i < text.endIndex { i = text.index(after: i) }
                    continue
                }
                if key == nil { word.append(ch) } else { value.append(ch) }
                i = text.index(after: i)
            }
            if let key, validKey(key) { result[key] = value }
        }
        return result
    }
}

// MARK: - Mapping to the launcher's options

enum ConfigMapping {
    /// The player's own controls: a shared config neither carries nor changes them.
    static let personal: Set<String> = Set(inputOptions.map(\.id)).union(PadOptions.keys)
        .union(["WINMAC_DUALSENSE_SWIPES", "WINMAC_MOUSE_PAD", "WINMAC_STEER_RAMP"])

    /// Switches that describe one machine's install or session, or that the launcher adds by itself.
    static let machine: Set<String> = [
        "WINMAC_TITLE_PROFILE", "WINMAC_GAME_DIR", "WINMAC_WINE_ARM64", "WINMAC_ARM64_TRANSLATOR",
        "WINMAC_METAL_HITCH_MS", "WINMAC_GPU", "RAYS_PLUS", "BRIDGE_DIR", runtimeKey,
    ]

    /// The Wine runtime choice (Rosetta or native ARM64) depends on what this Mac has installed: kept on apply.
    static let runtimeKey = "WINMAC_WINE_RUNTIME"

    static func shareable(_ key: String) -> Bool {
        !personal.contains(key) && !machine.contains(key) && validKeyForSharing(key)
    }

    private static func validKeyForSharing(_ key: String) -> Bool {
        SwitchLine.validKey(key) && key.range(of: #"_(DIR|PATH|FILE|ROOT|LOG|URL|EXE)$"#, options: .regularExpression) == nil
    }

    /// The switches of the current launch options that make sense on another Mac.
    static func switches(from settings: Settings) -> [String: String] {
        settings.environment.filter { shareable($0.key) && SwitchLine.safeValue($0.value) }
    }

    /// Settings with a config's switches in place of the current launch options. The game, its folder, the Wine
    /// runtime and the player's controls stay as they are.
    static func apply(_ switches: [String: String], to current: Settings) -> Settings {
        var out = current
        out.values = current.values.filter { personal.contains($0.key) || $0.key == runtimeKey }
        out.extra = current.extra.filter { personal.contains($0.key) }
        var rest = switches.filter { shareable($0.key) }

        // The launcher runs FSR 4 through the temporal path: WINMAC_FSR4 and its mode become one Upscaler choice.
        let fsr = rest.removeValue(forKey: "WINMAC_FSR4")
        let mode = rest.removeValue(forKey: "WINMAC_FSR4_MODE")
        let path = rest.removeValue(forKey: upscaler.id)
        let known = Set(upscaler.choices.map(\.0))
        if let fsr, fsr != "0" {
            let choice = "fsr4-" + (mode ?? "lite")
            if choice != "fsr4-lite" && known.contains(choice) { out.values[upscaler.id] = choice }
        } else if let path, known.contains(path), !path.hasPrefix("fsr4-") {
            out.values[upscaler.id] = path
        } else if fsr == "0" {
            out.values[upscaler.id] = "temporal"
        }

        if let quality = rest.removeValue(forKey: renderQuality.id), !["balanced", "58%"].contains(quality) {
            out.values[renderQuality.id] = quality
        }

        let options = Set(allOptions.map(\.id))
        for (key, value) in rest {
            if options.contains(key) { out.values[key] = value } else { out.extra[key] = value }
        }
        return out
    }
}

// MARK: - Configs saved on this Mac

struct SavedConfig: Codable, Identifiable, Equatable {
    var id = UUID()
    var name: String
    var created = Date()
    var values: [String: String]
    var extra: [String: String]
    /// The copy kept before a community config was applied, so that it can be restored.
    var backup = false
    /// The community id once it was shared.
    var sharedID: String?

    init(name: String, from settings: Settings, backup: Bool = false) {
        self.name = name
        values = settings.values
        extra = settings.extra
        self.backup = backup
    }

    init(name: String, switches: [String: String]) {
        let applied = ConfigMapping.apply(switches, to: Settings())
        self.name = name
        values = applied.values
        extra = applied.extra
    }

    /// Restores these launch options; the game and its folder stay as they are.
    func apply(to current: Settings) -> Settings {
        var out = current
        out.values = values
        out.extra = extra
        out.values[ConfigMapping.runtimeKey] = current.values[ConfigMapping.runtimeKey]
        return out
    }

    var settings: Settings {
        var s = Settings()
        s.values = values
        s.extra = extra
        return s
    }

    var switches: [String: String] { ConfigMapping.switches(from: settings) }
}

final class SavedConfigs {
    static let key = "communitySavedConfigs"
    private let defaults: UserDefaults
    private(set) var items: [SavedConfig]

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        items = defaults.data(forKey: Self.key).flatMap { try? JSONDecoder().decode([SavedConfig].self, from: $0) } ?? []
    }

    private func store() { defaults.set(try? JSONEncoder().encode(items), forKey: Self.key) }

    func add(_ config: SavedConfig) {
        // One backup is enough: the newest replaces the one before.
        if config.backup { items.removeAll(where: \.backup) }
        items.insert(config, at: 0)
        store()
    }

    func update(_ config: SavedConfig) {
        guard let i = items.firstIndex(where: { $0.id == config.id }) else { return }
        items[i] = config
        store()
    }

    func remove(_ id: UUID) {
        items.removeAll { $0.id == id }
        store()
    }
}

// MARK: - Server

enum CommunitySort: String, CaseIterable, Identifiable {
    case match, preferred, new
    var id: String { rawValue }
    var label: String {
        switch self {
        case .match: "For this Mac"
        case .preferred: "Preferred by people"
        case .new: "Newest"
        }
    }
}

struct CommunityError: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

struct CommunityClient {
    static let defaultBase = URL(string: "https://winmac.sahib.win")!
    var base: URL = ProcessInfo.processInfo.environment["WINMAC_COMMUNITY_URL"].flatMap(URL.init(string:)) ?? defaultBase
    var defaults: UserDefaults = .standard
    var session: URLSession = .shared

    /// A random id for this install: it lets the server count one prefer per install and lets the uploader
    /// remove their own configs. Nothing else about the player is sent.
    var installID: String {
        if let id = defaults.string(forKey: "communityInstallID") { return id }
        let id = UUID().uuidString.lowercased()
        defaults.set(id, forKey: "communityInstallID")
        return id
    }

    private func request(_ path: String, method: String = "GET", query: [URLQueryItem] = [], body: Data? = nil) -> URLRequest {
        var components = URLComponents(url: base.appendingPathComponent(path), resolvingAgainstBaseURL: false)!
        if !query.isEmpty { components.queryItems = query }
        var r = URLRequest(url: components.url!, timeoutInterval: 12)
        r.httpMethod = method
        r.cachePolicy = .reloadIgnoringLocalCacheData
        r.setValue(installID, forHTTPHeaderField: "X-WinMac-Install")
        r.setValue("WinMac-launcher", forHTTPHeaderField: "User-Agent")
        if let body {
            r.httpBody = body
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        return r
    }

    private struct Failure: Decodable { let error: String }

    private func send<T: Decodable>(_ r: URLRequest, as type: T.Type) async throws -> T {
        let (data, response) = try await session.data(for: r)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let message = (try? JSONDecoder().decode(Failure.self, from: data))?.error ?? "The server answered \(status)."
            throw CommunityError(message: message.prefix(1).uppercased() + message.dropFirst())
        }
        return try JSONDecoder().decode(T.self, from: data)
    }

    func list(sort: CommunitySort, onlyThisMac: Bool, mine: Bool = false) async throws -> [CommunityConfig] {
        struct Page: Decodable { let configs: [CommunityConfig] }
        let hw = MacHardware.hardware
        var q = [URLQueryItem(name: "sort", value: sort.rawValue), URLQueryItem(name: "limit", value: "100"),
                 URLQueryItem(name: "chip", value: hw.chip ?? ""), URLQueryItem(name: "ram", value: String(MacHardware.ramGB))]
        if let family = hw.family { q.append(URLQueryItem(name: "family", value: String(family))) }
        if onlyThisMac { q += [URLQueryItem(name: "onlyFamily", value: "1"), URLQueryItem(name: "onlyRam", value: "1")] }
        if mine { q.append(URLQueryItem(name: "mine", value: "1")) }
        return try await send(request("v1/configs", query: q), as: Page.self).configs
    }

    struct Upload: Encodable {
        var name: String
        var author: String
        var note: String
        var fps: Double?
        var hardware: CommunityConfig.Hardware
        var switches: [String: String]
    }

    struct Uploaded: Decodable {
        let id: String
        let dropped: [String]?
    }

    func upload(_ config: Upload) async throws -> Uploaded {
        try await send(request("v1/configs", method: "POST", body: try JSONEncoder().encode(config)), as: Uploaded.self)
    }

    struct Preference: Decodable { let prefers: Int; let preferred: Bool }

    func prefer(_ id: String, _ on: Bool) async throws -> Preference {
        try await send(request("v1/configs/\(id)/prefer", method: on ? "PUT" : "DELETE"), as: Preference.self)
    }

    func report(_ id: String, reason: String) async throws {
        struct Done: Decodable { let reported: Bool }
        _ = try await send(request("v1/configs/\(id)/report", method: "POST",
                                   body: try JSONEncoder().encode(["reason": reason])), as: Done.self)
    }

    func delete(_ id: String) async throws {
        struct Done: Decodable { let deleted: String }
        _ = try await send(request("v1/configs/\(id)", method: "DELETE"), as: Done.self)
    }

    func link(_ id: String) -> URL { URL(string: base.absoluteString + "/#" + id)! }
}

// MARK: - Built-in sets

/// Shown when the server cannot be reached: the first configs, as in tools/community/seed.sql.
let builtinConfigs: [CommunityConfig] = [
    CommunityConfig(
        id: "c_m5prorays1", name: "1080p Balanced, FSR 4 Lite, hardware rays", author: "sahib453 (maintainer)",
        note: "The maintainer’s test setup: 1920 × 1080 output, Balanced render scale (58%), FSR 4 Lite upscaling and hardware rays. Measured with frame generation off, then on.",
        hardware: .init(chip: "M5 Pro", family: 10, ramGB: 24, macos: "27.2"),
        switches: ["RAYS": "1", "WINMAC_FIDELITYFX_METALFX": "temporal", "WINMAC_FSR4": "412", "WINMAC_FSR4_MODE": "lite",
                   "WINMAC_OUTPUT": "1920x1080", "WINMAC_UPSCALER_MODE": "balanced"],
        verified: true),
    CommunityConfig(
        id: "c_m1max32bal", name: "Balanced 1080p, no rays", author: "Community (PR #390)",
        note: "Measured on an M1 Max with 32 GB. Fill lighting (RAYS=0), FSR 4 Lite temporal upscaling at 1920 × 1080, frame generation off.",
        hardware: .init(chip: "M1 Max", family: 7, ramGB: 32),
        switches: SwitchLine.parse("""
            RAYS='0' WINMAC_APU_ASYNC='1' WINMAC_AUDIO_CUSHION_MS='20' WINMAC_AUDIO_DIAG='0' WINMAC_AUDIO_PRIORITY='1'
            WINMAC_AUDIO_STEADY='1' WINMAC_CROWD_DENSITY='0.2' WINMAC_DEPTH_OF_FIELD='0' WINMAC_DRAW_SCALE='0.5'
            WINMAC_DSP_ASYNC='1' WINMAC_DSTORAGE_MEMCACHE='1' WINMAC_DSTORAGE_MEMCACHE_CHECK='1'
            WINMAC_DSTORAGE_MEMCACHE_MB='256' WINMAC_DSTORAGE_MEMCACHE_ZLIB='1' WINMAC_DSTORAGE_MEMCACHE_ZLIB_MB='128'
            WINMAC_DSTORAGE_ZLIB='1' WINMAC_FIDELITYFX_METALFX='temporal' WINMAC_FSR4='412' WINMAC_FSR4_MODE='lite'
            WINMAC_GPU='metal' WINMAC_LOW_LATENCY='on' WINMAC_METALFX_FG_CLEAN='0' WINMAC_METALFX_FG_SPACING='2'
            WINMAC_METALFX_SHARPNESS='0' WINMAC_METAL_F16_RNE='1' WINMAC_METAL_FPS_OVERLAY='1'
            WINMAC_METAL_INIT_PROBE_RAYS='0' WINMAC_METAL_NO_APP_NAP='1' WINMAC_METAL_SINGLE_CLAMP='1'
            WINMAC_METAL_TEX_MIP_DROP='1' WINMAC_NO_HANG_WATCHDOG='1' WINMAC_OUTPUT='1920x1080'
            WINMAC_PREWARM_PIPELINES='0' WINMAC_SHADOW_26='1' WINMAC_SPATIAL_QUEUE='0' WINMAC_TRAFFIC_DENSITY='0.2'
            WINMAC_UPSCALER_MODE='55%' WINMAC_WAIT_FOR_CULL='0'
            """)),
    CommunityConfig(
        id: "c_16gb1080bl", name: "1080p Balanced", author: "Community (PR #390)",
        note: "16 GB base set. Keeps the shader cache, FG_PROJECT=1 and the QOL defaults: 1080p output with balanced upscaling and FSR 4 off.",
        hardware: .init(ramGB: 16),
        switches: SwitchLine.parse("""
            RAYS='0' WINMAC_AUDIO_CUSHION_MS='20' WINMAC_CROWD_DENSITY='0.2' WINMAC_DEPTH_OF_FIELD='0'
            WINMAC_DRAW_SCALE='0.5' WINMAC_DSTORAGE_BATCH='1' WINMAC_FSR4='0' WINMAC_METALFX_SHARPNESS='0'
            WINMAC_METAL_F16_RNE='1' WINMAC_METAL_GOVERNOR='0' WINMAC_METAL_RETINA='0' WINMAC_METAL_SINGLE_CLAMP='1'
            WINMAC_METAL_TEX_MIP_DROP='1' WINMAC_SET='16gb' WINMAC_SHADOW_26='1' WINMAC_TRAFFIC_DENSITY='0.2'
            WINMAC_UPSCALER_MODE='balanced'
            """)),
    CommunityConfig(
        id: "c_16gb720fps", name: "720p Max FPS", author: "Community (PR #390)",
        note: "16 GB base set. 720p output with quality upscaling and frame-generation projection off for the biggest GPU and heat drop on a 10-core fanless Air.",
        hardware: .init(ramGB: 16),
        switches: SwitchLine.parse("""
            RAYS='0' WINMAC_AUDIO_CUSHION_MS='20' WINMAC_CROWD_DENSITY='0.2' WINMAC_DEPTH_OF_FIELD='0'
            WINMAC_DRAW_SCALE='0.5' WINMAC_DSTORAGE_BATCH='1' WINMAC_FSR4='0' WINMAC_METALFX_FG_PROJECT='0'
            WINMAC_METALFX_SHARPNESS='0' WINMAC_METAL_F16_RNE='1' WINMAC_METAL_GOVERNOR='0' WINMAC_METAL_RETINA='0'
            WINMAC_METAL_SINGLE_CLAMP='1' WINMAC_METAL_TEX_MIP_DROP='1' WINMAC_OUTPUT='1280x720' WINMAC_SET='16gb'
            WINMAC_SHADOW_26='1' WINMAC_TRAFFIC_DENSITY='0.2' WINMAC_UPSCALER_MODE='quality'
            """)),
]
