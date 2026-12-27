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
                await stopAndDrain(process, outputGroup: group, outHandle: outHandle, errHandle: errHandle)
                throw CancellationError()
            }
            if Date() >= deadline {
                await stopAndDrain(process, outputGroup: group, outHandle: outHandle, errHandle: errHandle)
                throw ExtractError.timeout
            }
            try? await Task.sleep(nanoseconds: 40_000_000)
        }

        let code = process.terminationStatus
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            group.notify(queue: .global()) { continuation.resume() }
        }
        outHandle.closeFile()
        errHandle.closeFile()
        return ProcessResult(stdout: collector.stdout, stderr: collector.stderr, exitCode: code)
    }

    /// Terminates the child, waits (bounded) for it to exit and for the stdout/stderr readers
    /// to reach EOF, then releases the pipe handles. Without this, timed-out or cancelled
    /// runs leaked two blocked reader threads and their file descriptors.
    private static func stopAndDrain(_ process: Process, outputGroup: DispatchGroup, outHandle: FileHandle, errHandle: FileHandle) async {
        if process.isRunning {
            process.terminate()
            for _ in 0..<12 {
                if !process.isRunning { break }
                await sleepIgnoringCancellation(50_000_000)
            }
            if process.isRunning {
                kill(process.processIdentifier, SIGKILL)
                for _ in 0..<20 {
                    if !process.isRunning { break }
                    await sleepIgnoringCancellation(50_000_000)
                }
            }
        }
        // Wait briefly for readers to see EOF. A descendant process that inherited the pipe
        // could keep it open, so don't hang the caller indefinitely.
        let waiter = DrainWaiter()
        let drained = await withTaskGroup(of: Bool.self) { tasks -> Bool in
            tasks.addTask { await waiter.wait(for: outputGroup) }
            tasks.addTask {
                await sleepIgnoringCancellation(300_000_000)
                waiter.cancel()
                return false
            }
            let first = await tasks.next() ?? false
            tasks.cancelAll()
            return first
        }
        if drained {
            outHandle.closeFile()
            errHandle.closeFile()
        }
    }

    private static func sleepIgnoringCancellation(_ nanoseconds: UInt64) async {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            DispatchQueue.global().asyncAfter(deadline: .now() + .nanoseconds(Int(nanoseconds))) {
                continuation.resume()
            }
        }
    }
}

private final class DrainWaiter: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Bool, Never>?
    private var finished = false

    func wait(for group: DispatchGroup) async -> Bool {
        await withCheckedContinuation { (continuation: CheckedContinuation<Bool, Never>) in
            lock.lock()
            if finished {
                lock.unlock()
                continuation.resume(returning: false)
                return
            }
            self.continuation = continuation
            lock.unlock()
            group.notify(queue: .global()) { [weak self] in
                guard let self else { return }
                self.lock.lock()
                self.finished = true
                let pending = self.continuation
                self.continuation = nil
                self.lock.unlock()
                pending?.resume(returning: true)
            }
        }
    }

    func cancel() {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        pending?.resume(returning: false)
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
