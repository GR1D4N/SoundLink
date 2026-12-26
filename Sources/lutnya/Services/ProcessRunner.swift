import Foundation

struct ProcessResult: Sendable {
    let stdout: Data
    let stderr: Data
    let exitCode: Int32
}

enum ProcessRunner {
    /// Runs a CLI tool without blocking the main actor. Output is drained on background
    /// queues while the process runs, so large playlists never deadlock on a full pipe buffer.
    static func run(executable: URL, arguments: [String], timeout: TimeInterval = 60) async throws -> ProcessResult {
        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice

        let outPipe = Pipe()
        let errPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = errPipe

        var env = ProcessInfo.processInfo.environment
        let extraPaths = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        let existing = (env["PATH"] ?? "").split(separator: ":").map(String.init)
        var seen = Set<String>()
        var merged: [String] = []
        for p in extraPaths + existing where !p.isEmpty && seen.insert(p).inserted {
            merged.append(p)
        }
        env["PATH"] = merged.joined(separator: ":")
        process.environment = env

        try process.run()

        let collector = OutputCollector()
        let group = DispatchGroup()
        let outHandle = outPipe.fileHandleForReading
        let errHandle = errPipe.fileHandleForReading

        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = outHandle.readDataToEndOfFile()
            collector.setStdout(data)
            group.leave()
        }
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = errHandle.readDataToEndOfFile()
            collector.setStderr(data)
            group.leave()
        }

        let deadline = Date().addingTimeInterval(timeout)
        while process.isRunning {
            if Task.isCancelled {
                stop(process)
                throw CancellationError()
            }
            if Date() >= deadline {
                stop(process)
                throw ExtractError.timeout
            }
            try? await Task.sleep(nanoseconds: 40_000_000)
        }

        let code = process.terminationStatus
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            group.notify(queue: .global()) { continuation.resume() }
        }
        return ProcessResult(stdout: collector.stdout, stderr: collector.stderr, exitCode: code)
    }

    private static func stop(_ process: Process) {
        guard process.isRunning else { return }
        process.terminate()
        let pid = process.processIdentifier
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.6) {
            if process.isRunning { kill(pid, SIGKILL) }
        }
    }
}

private final class OutputCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var outData = Data()
    private var errData = Data()

    func setStdout(_ data: Data) {
        lock.lock()
        outData = data
        lock.unlock()
    }

    func setStderr(_ data: Data) {
        lock.lock()
        errData = data
        lock.unlock()
    }

    var stdout: Data {
        lock.lock()
        defer { lock.unlock() }
        return outData
    }

    var stderr: Data {
        lock.lock()
        defer { lock.unlock() }
        return errData
    }
}
