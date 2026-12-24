import AppKit
import Darwin

// This process only observes the log. Closing it leaves the offline build running.
final class Prewarm: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let panel = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 490, height: 180),
                         styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
    let stage = NSTextField(labelWithString: "Reading shader pack")
    let percent = NSTextField(labelWithString: "")
    let counts = NSTextField(labelWithString: "Checking the local cache…")
    let detail = NSTextField(labelWithString: "The first run can take a while.")
    let bar = NSProgressIndicator()
    let file: FileHandle
    let parent: pid_t
    var pending = Data()
    var finished = false
    var totalSteps = 1
    var isPipelines = false
    var willLaunch = false
    var stageStart = Date()
    var hasDeterminateProgress = false
    var pipelineSummary: String?
    var shaderSummary: String?
    let ansiPattern = try! NSRegularExpression(pattern: #"\x1B\[[0-9;]*[A-Za-z]"#)
    let containerPattern = try! NSRegularExpression(pattern: #"(\d+) of (\d+) containers"#)
    let metalProgressPattern = try! NSRegularExpression(pattern: #";\s*metal:\s*(\d+)\s+IR,\s*(\d+)\s+compute"#)
    let containersDonePattern = try! NSRegularExpression(pattern: #"^containers\s+(\d+)\s+in\s+([0-9.]+)\s*s:\s*(\d+)\s+already cached,\s*(\d+)\s+translated"#)
    let pipelineProgressPattern = try! NSRegularExpression(pattern: #"(\d+) of (\d+) pipelines to make"#)
    let pipelineResolvedPattern = try! NSRegularExpression(pattern: #";\s*(\d+)\s+Metal states resolved"#)
    let pipelineDonePattern = try! NSRegularExpression(pattern: #"^Metal pipelines:\s*(\d+)\s+of\s+(\d+)\s+resolved(?:\s*\([^)]*\))?,\s*(\d+)\s+skipped,\s*(\d+)\s+archive hits,\s*(\d+)\s+added"#)
    let pipelineAllCachedPattern = try! NSRegularExpression(pattern: #"^Metal pipelines:\s*all\s+(\d+)\s+(recent )?pipelines already cached"#)

    init(file: FileHandle, parent: pid_t) {
        self.file = file
        self.parent = parent
        super.init()
        panel.title = "WinMac • Shader pack"
        panel.delegate = self
        panel.isReleasedWhenClosed = false
        let content = panel.contentView!
        let heading = NSStackView(views: [stage, NSView(), percent])
        stage.font = .systemFont(ofSize: 19, weight: .semibold)
        percent.font = .monospacedDigitSystemFont(ofSize: 16, weight: .medium)
        percent.textColor = .controlAccentColor
        counts.font = .monospacedDigitSystemFont(ofSize: 13, weight: .regular)
        detail.textColor = .secondaryLabelColor
        detail.font = .systemFont(ofSize: 12)
        detail.lineBreakMode = .byWordWrapping
        detail.maximumNumberOfLines = 2
        bar.style = .bar
        bar.isIndeterminate = true
        bar.startAnimation(nil)
        let stack = NSStackView(views: [heading, bar, counts, detail])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 24),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -24),
            stack.centerYAnchor.constraint(equalTo: content.centerYAnchor),
            heading.widthAnchor.constraint(equalTo: stack.widthAnchor),
            bar.widthAnchor.constraint(equalTo: stack.widthAnchor),
            detail.widthAnchor.constraint(equalTo: stack.widthAnchor)
        ])
        panel.center()
    }

    func formatElapsed(_ seconds: Int) -> String {
        String(format: "%d:%02d", seconds / 60, seconds % 60)
    }

    func enterPipelinesStage(recent: Bool = false) {
        isPipelines = true
        stageStart = Date()
        hasDeterminateProgress = false
        panel.title = "WinMac • Metal pipelines"
        panel.level = .floating
        if totalSteps > 1 {
            stage.stringValue = "Building Metal pipelines (2/\(totalSteps))"
        } else {
            stage.stringValue = recent ? "Preparing recent Metal pipelines" : "Building Metal pipelines"
        }
        percent.stringValue = "0:00"
        counts.stringValue = recent ? "Indexing recent shader pack pipelines…" : "Indexing shader pack pipelines…"
        detail.stringValue = "Compiling Metal graphics and compute pipelines ahead of play."
        bar.isHidden = false
        bar.isIndeterminate = true
        bar.startAnimation(nil)
        panel.orderFrontRegardless()
    }

    func update(_ rawLine: String) {
        let rawText = rawLine as NSString
        let line = ansiPattern.stringByReplacingMatches(
            in: rawLine,
            range: NSRange(location: 0, length: rawText.length),
            withTemplate: ""
        )
        if line.hasPrefix("WINMAC_STEPS ") {
            if let n = Int(line.dropFirst("WINMAC_STEPS ".count).trimmingCharacters(in: .whitespaces)), n >= 1 {
                totalSteps = n
            }
            return
        }
        if line == "WINMAC_LAUNCH 1" {
            willLaunch = true
            return
        }
        if line == "WINMAC_STAGE shaders" {
            stageStart = Date()
            hasDeterminateProgress = false
            panel.title = "WinMac • Shader pack"
            panel.level = .floating
            stage.stringValue = totalSteps > 1 ? "Translating shaders (1/\(totalSteps))" : "Processing shader pack"
            percent.stringValue = "0:00"
            counts.stringValue = "Scanning shader pack against local cache…"
            detail.stringValue = totalSteps > 1
                ? "Translating shaders before building Metal pipelines."
                : "Warming shaders, Metal IR, and standalone compute pipelines."
            bar.isHidden = false
            bar.isIndeterminate = true
            bar.startAnimation(nil)
            panel.orderFrontRegardless()
            return
        }
        if line == "WINMAC_STAGE pipelines" {
            enterPipelinesStage(recent: totalSteps == 1)
            return
        }
        if line == "Indexing recent shader pack pipelines..." {
            enterPipelinesStage(recent: true)
            return
        }
        if line == "Indexing shader pack pipelines..." {
            enterPipelinesStage(recent: false)
            return
        }
        if line.hasPrefix("WINMAC_END ") {
            finished = true
            panel.level = .normal
            let ok = line == "WINMAC_END 0"
            if ok {
                if willLaunch {
                    stage.stringValue = "Ready — launching game…"
                } else if isPipelines {
                    stage.stringValue = "Metal pipelines ready"
                } else {
                    stage.stringValue = "Shader pack processed"
                }
                let combined = [pipelineSummary, shaderSummary].compactMap { $0 }.joined(separator: " ")
                counts.stringValue = combined.isEmpty ? "Shaders, Metal IR, and Metal pipelines are ready." : combined
            } else {
                stage.stringValue = "Preparation failed"
                counts.stringValue = "See the launch log for details."
            }
            percent.stringValue = ""
            bar.isHidden = true
            detail.stringValue = ""
            if ok { DispatchQueue.main.asyncAfter(deadline: .now() + (willLaunch ? 1.0 : 1.5)) { NSApp.terminate(nil) } }
            return
        }

        let text = line as NSString
        let range = NSRange(location: 0, length: text.length)

        if line.contains("No matching history.") {
            pipelineSummary = "No recent pipeline history yet — play once first."
            return
        }

        if let m = pipelineAllCachedPattern.firstMatch(in: line, range: range),
           let cached = Int(text.substring(with: m.range(at: 1))) {
            pipelineSummary = "All \(cached.formatted()) Metal pipelines already cached."
            return
        }

        if let m = pipelineDonePattern.firstMatch(in: line, range: range),
           let resolved = Int(text.substring(with: m.range(at: 1))),
           let total = Int(text.substring(with: m.range(at: 2))),
           let added = Int(text.substring(with: m.range(at: 5))) {
            pipelineSummary = "\(resolved.formatted()) of \(total.formatted()) Metal pipelines ready (\(added.formatted()) compiled)."
            return
        }

        if line.contains("Shader pack scan skipped (previously processed).") {
            shaderSummary = "Shader pack already up to date."
            return
        }

        if let m = containersDonePattern.firstMatch(in: line, range: range),
           let cached = Int(text.substring(with: m.range(at: 3))),
           let translated = Int(text.substring(with: m.range(at: 4))) {
            let dur = text.substring(with: m.range(at: 2))
            shaderSummary = "Shaders ready (\(translated.formatted()) translated, \(cached.formatted()) cached in \(dur)s)."
            return
        }

        if let m = pipelineProgressPattern.firstMatch(in: line, range: range),
           let done = Int(text.substring(with: m.range(at: 1))),
           let total = Int(text.substring(with: m.range(at: 2))), total > 0 {
            let clamped = min(done, total)
            isPipelines = true
            hasDeterminateProgress = true
            stage.stringValue = totalSteps > 1 ? "Building Metal pipelines (2/\(totalSteps))" : "Building Metal pipelines"
            let value = min(100.0, Double(clamped) / Double(total) * 100.0)
            percent.stringValue = "\(Int(value))%"
            counts.stringValue = "\(clamped.formatted()) of \(total.formatted())   ·   \((total - clamped).formatted()) left"
            if let rm = pipelineResolvedPattern.firstMatch(in: line, range: range),
               let resolved = Int(text.substring(with: rm.range(at: 1))) {
                detail.stringValue = "\(resolved.formatted()) Metal pipelines compiled into the archive."
            } else {
                detail.stringValue = "Compiling Metal graphics and compute pipelines ahead of play."
            }
            bar.stopAnimation(nil)
            bar.isIndeterminate = false
            bar.doubleValue = value
            bar.setAccessibilityLabel(stage.stringValue)
            return
        }

        guard let m = containerPattern.firstMatch(in: line, range: range),
              let done = Int(text.substring(with: m.range(at: 1))),
              let total = Int(text.substring(with: m.range(at: 2))), total > 0 else { return }
        let clamped = min(done, total)
        hasDeterminateProgress = true
        stage.stringValue = totalSteps > 1 ? "Translating shaders (1/\(totalSteps))" : "Processing shader pack"
        let value = min(100.0, Double(clamped) / Double(total) * 100.0)
        percent.stringValue = "\(Int(value))%"
        counts.stringValue = "\(clamped.formatted()) of \(total.formatted())   ·   \((total - clamped).formatted()) left"
        if let mm = metalProgressPattern.firstMatch(in: line, range: range),
           let ir = Int(text.substring(with: mm.range(at: 1))),
           let comp = Int(text.substring(with: mm.range(at: 2))) {
            detail.stringValue = "Metal IR: \(ir.formatted())   ·   Compute pipelines: \(comp.formatted())"
        } else {
            detail.stringValue = totalSteps > 1
                ? "Translating shaders before building Metal pipelines."
                : "Building shaders, Metal IR, and standalone compute pipelines."
        }
        bar.stopAnimation(nil)
        bar.isIndeterminate = false
        bar.doubleValue = value
        bar.setAccessibilityLabel(stage.stringValue)
    }

    func poll() {
        guard !finished else { return }
        pending.append(file.readDataToEndOfFile())
        while let end = pending.firstIndex(of: 10) {
            update(String(decoding: pending[..<end], as: UTF8.self))
            pending.removeSubrange(...end)
        }
        if !finished && !hasDeterminateProgress {
            percent.stringValue = formatElapsed(max(0, Int(Date().timeIntervalSince(stageStart))))
        }
        if !finished && kill(parent, 0) != 0 && errno == ESRCH { NSApp.terminate(nil) }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        poll()
        if finished {
            NSApp.terminate(nil)
            return
        }
        Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in self?.poll() }
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.level = .floating
        panel.center()
        panel.orderFrontRegardless()
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    func windowWillClose(_ notification: Notification) { NSApp.terminate(nil) }
}

guard CommandLine.arguments.count == 3, let file = FileHandle(forReadingAtPath: CommandLine.arguments[1]),
      let parent = pid_t(CommandLine.arguments[2]), parent > 0 else { exit(2) }
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let observer = Prewarm(file: file, parent: parent)
app.delegate = observer
app.run()
