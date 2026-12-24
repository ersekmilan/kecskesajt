import AppKit
import CryptoKit
import Combine

struct Release: Decodable {
    struct Asset: Decodable {
        let name: String
        let digest: String?
    }
    let tag_name: String
    let assets: [Asset]
    let draft: Bool
    let prerelease: Bool
    /// The Git mirror that offered this release when GitHub did not answer. Such a release has no ZIP or checksum:
    /// mirror-update.sh installs it from its SSH-signed tag.
    var mirror: String? = nil

    var archive: String { "WinMac-\(tag_name)-macOS-arm64.zip" }
    var digest: String? { assets.first { $0.name == archive }?.digest }

    func newer(than current: String) -> Bool {
        guard !draft, !prerelease,
              tag_name.range(of: #"^v[0-9]+[.][0-9]+[.][0-9]+\z"#, options: .regularExpression) != nil else { return false }
        return current.compare(String(tag_name.dropFirst()), options: .numeric) == .orderedAscending
    }

    func install(in directory: URL, resources: URL) async throws {
        if let mirror {
            let signers = resources.appendingPathComponent("release-signers.txt")
            return try Self.run(resources.appendingPathComponent("mirror-update.sh"),
                                [directory.path, mirror, tag_name, signers.path])
        }
        guard let digest, digest.hasPrefix("sha256:") else {
            throw UpdateError("GitHub has no SHA-256 checksum for this release.")
        }
        let url = URL(string: "https://github.com/sahib453/WinMac/releases/download/\(tag_name)/\(archive)")!
        let (file, response) = try await URLSession.shared.download(from: url)
        defer { try? FileManager.default.removeItem(at: file) }
        try Self.validate(response)
        let bytes = try Data(contentsOf: file, options: .mappedIfSafe)
        let hash = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        guard digest == "sha256:" + hash else { throw UpdateError("The downloaded checksum did not match.") }
        try Self.run(resources.appendingPathComponent("update.sh"), [directory.path, file.path, tag_name])
    }

    private static func run(_ script: URL, _ arguments: [String]) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = [script.path] + arguments
        process.standardInput = FileHandle.nullDevice
        let pipe = Pipe()
        process.standardError = pipe
        process.standardOutput = pipe
        try process.run()
        let output = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            throw UpdateError(String(decoding: output.suffix(500), as: UTF8.self))
        }
    }

    static func validate(_ response: URLResponse) throws {
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              response.url?.scheme == "https" else { throw UpdateError("Couldn’t reach the GitHub release. Try again later.") }
    }

    /// The newest release tag in `git ls-remote` output from a mirror.
    static func newest(lsRemote output: String, mirror: String) -> Release? {
        output.split(separator: "\n").compactMap { line -> Release? in
            guard let ref = line.split(separator: "\t").last, ref.hasPrefix("refs/tags/") else { return nil }
            let release = Release(tag_name: String(ref.dropFirst(10)), assets: [], draft: false, prerelease: false,
                                  mirror: mirror)
            return release.newer(than: "0") ? release : nil
        }.max { $0.tag_name.compare($1.tag_name, options: .numeric) == .orderedAscending }
    }

    /// Lists a mirror's release tags with Git, given 20 s. Nil when the mirror did not answer.
    static func tags(at mirror: String) async -> String? {
        await withCheckedContinuation { done in
            DispatchQueue.global().async {
                let process = Process()
                process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
                process.arguments = ["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=15",
                                     "ls-remote", "--tags", "--refs", mirror, "refs/tags/v*"]
                var environment = ProcessInfo.processInfo.environment
                environment["GIT_TERMINAL_PROMPT"] = "0"
                process.environment = environment
                let pipe = Pipe()
                process.standardOutput = pipe
                process.standardError = FileHandle.nullDevice
                process.standardInput = FileHandle.nullDevice
                guard (try? process.run()) != nil else { return done.resume(returning: nil) }
                let stop = DispatchWorkItem { process.terminate() }
                DispatchQueue.global().asyncAfter(deadline: .now() + 20, execute: stop)
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                stop.cancel()
                done.resume(returning: process.terminationStatus == 0 ? String(decoding: data, as: UTF8.self) : nil)
            }
        }
    }
}

struct UpdateError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

@MainActor
final class Updater: ObservableObject {
    @Published var available: Release?
    @Published var checking = false
    @Published var installing = false
    @Published var notice: String?
    private var started = false

    /// HTTPS Git mirrors (one per line in mirrors.txt), asked when GitHub does not answer.
    static var mirrors: [String] {
        guard let url = Bundle.main.url(forResource: "mirrors", withExtension: "txt"),
              let text = try? String(contentsOf: url, encoding: .utf8) else { return [] }
        return text.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { $0.hasPrefix("https://") }
    }

    func check(manual: Bool = false) {
        guard !checking, !installing, manual || !started else { return }
        started = true
        checking = true
        Task {
            defer { checking = false }
            guard let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String else {
                if manual { notice = "Can’t read the installed version." }
                return
            }
            do {
                let url = URL(string: "https://api.github.com/repos/sahib453/WinMac/releases/latest")!
                let request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 15)
                let (data, response) = try await URLSession.shared.data(for: request)
                try Release.validate(response)
                let release = try JSONDecoder().decode(Release.self, from: data)
                available = release.newer(than: version) ? release : nil
                if manual && available == nil { notice = "WinMac v\(version) is up to date." }
            } catch {
                // GitHub did not answer: ask the mirrors, in order, for a newer signed release tag.
                for mirror in Self.mirrors {
                    guard let output = await Release.tags(at: mirror) else { continue }
                    let release = Release.newest(lsRemote: output, mirror: mirror)
                    available = release.flatMap { $0.newer(than: version) ? $0 : nil }
                    if manual && available == nil {
                        notice = "WinMac v\(version) is up to date. GitHub didn’t answer, so a mirror was checked."
                    }
                    return
                }
                if manual { notice = error.localizedDescription }
            }
        }
    }

    func install() {
        guard let release = available, !installing, !checking,
              let resources = Bundle.main.resourceURL else { return }
        installing = true
        Task {
            do {
                try await release.install(in: root, resources: resources)
                available = nil
                let configuration = NSWorkspace.OpenConfiguration()
                configuration.createsNewApplicationInstance = true
                do {
                    _ = try await NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: configuration)
                    NSApp.terminate(nil)
                } catch {
                    notice = "Update installed. Quit and reopen WinMac.app to finish."
                }
            } catch {
                notice = "Update failed. \(error.localizedDescription)"
            }
            installing = false
        }
    }
}
