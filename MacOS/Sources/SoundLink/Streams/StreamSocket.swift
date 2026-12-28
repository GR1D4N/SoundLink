import Foundation

/// A WebSocket connection to a live-stream endpoint. Used both for the chat
/// channel (text JSON messages) and for the broadcaster's audio ingest (binary
/// AAC frames). Owns its URLSession task and reports connection changes.
@MainActor
final class StreamSocket: NSObject, URLSessionWebSocketDelegate {
    enum State: Equatable {
        case connecting
        case connected
        case disconnected(reason: String?)
    }

    private let url: URL
    private let token: String
    private var task: URLSessionWebSocketTask?
    private var session: URLSession?
    private var stopped = false
    /// Binary audio frames handed to URLSession but not yet sent. Frames above
    /// the limits are dropped instead of piling up in URLSession's queue: ADTS
    /// is self-synchronising, so a lost chunk is a small audio glitch, while an
    /// unbounded backlog turns a slow uplink into minutes of latency.
    private var inFlightBytes = 0
    private var inFlightFrames = 0
    private static let maxInFlightBytes = 512 * 1024
    private static let maxInFlightFrames = 64

    var onMessage: ((StreamSocketMessage) -> Void)?
    var onStateChange: ((State) -> Void)?
    /// Reports the close frame the peer sent, when one arrived. The store needs
    /// the code to tell a policy-protocol chat ban (1008) from a plain network
    /// drop; a normal `finish()` never fires it.
    var onCloseCode: ((URLSessionWebSocketTask.CloseCode, String?) -> Void)?

    init(url: URL, token: String) {
        self.url = url
        self.token = token
        super.init()
    }

    func start() {
        stopped = false
        inFlightBytes = 0
        inFlightFrames = 0
        let cfg = URLSessionConfiguration.default
        cfg.timeoutIntervalForRequest = 10
        session = URLSession(configuration: cfg, delegate: self, delegateQueue: nil)
        var request = URLRequest(url: url)
        // Tokens go in the handshake header; the query string is logged by
        // reverse proxies and should stay free of secrets.
        if !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let t = session!.webSocketTask(with: request)
        task = t
        onStateChange?(.connecting)
        t.resume()
        receiveNext()
    }

    func send(_ object: [String: Any]) {
        guard let task, let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        let message = URLSessionWebSocketTask.Message.string(String(data: data, encoding: .utf8) ?? "")
        task.send(message) { [weak self] error in
            guard let error, (error as NSError).code != NSURLErrorCancelled else { return }
            Task { @MainActor in self?.fail(error) }
        }
    }

    /// Sends one binary audio chunk (broadcaster ingest only). Returns false
    /// when the frame was dropped because too much audio is already in flight.
    @discardableResult
    func send(data: Data) -> Bool {
        guard let task else { return false }
        let bytes = data.count
        if inFlightBytes + bytes > Self.maxInFlightBytes || inFlightFrames >= Self.maxInFlightFrames {
            return false
        }
        inFlightBytes += bytes
        inFlightFrames += 1
        task.send(.data(data)) { [weak self] error in
            Task { @MainActor in
                guard let self else { return }
                self.inFlightBytes = max(0, self.inFlightBytes - bytes)
                self.inFlightFrames = max(0, self.inFlightFrames - 1)
                if let error, (error as NSError).code != NSURLErrorCancelled {
                    self.fail(error)
                }
            }
        }
        return true
    }

    func finish() {
        stopped = true
        inFlightBytes = 0
        inFlightFrames = 0
        task?.cancel(with: .goingAway, reason: nil)
        session?.invalidateAndCancel()
        task = nil
    }

    private func receiveNext() {
        guard let task, !stopped else { return }
        task.receive { [weak self] result in
            Task { @MainActor in
                guard let self, !self.stopped else { return }
                switch result {
                case .success(let message):
                    switch message {
                    case .string(let text):
                        if let data = text.data(using: .utf8), let decoded = StreamSocketMessage(json: data) {
                            self.onMessage?(decoded)
                        }
                    case .data(let data):
                        if let decoded = StreamSocketMessage(json: data) {
                            self.onMessage?(decoded)
                        }
                    @unknown default:
                        break
                    }
                    self.receiveNext()
                case .failure(let error):
                    self.fail(error)
                }
            }
        }
    }

    private func fail(_ error: Error) {
        guard !stopped else { return }
        stopped = true
        inFlightBytes = 0
        inFlightFrames = 0
        task?.cancel()
        session?.finishTasksAndInvalidate()
        task = nil
        let ns = error as NSError
        let text: String?
        if ns.code == NSURLErrorCancelled {
            text = nil
        } else if ns.domain == NSURLErrorDomain {
            text = "Нет связи с сервером"
        } else {
            text = error.localizedDescription
        }
        onStateChange?(.disconnected(reason: text))
    }

    nonisolated func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didOpenWithProtocol protocol: String?) {
        Task { @MainActor in
            guard !self.stopped else { return }
            self.onStateChange?(.connected)
        }
    }

    // The server closes a spam-kicked chat with 1008; the reason text (e.g.
    // "chat_spam") distinguishes it from a network failure the store would
    // otherwise auto-reconnect.
    nonisolated func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didCloseWith closeCode: URLSessionWebSocketTask.CloseCode, reason: Data?) {
        let text = reason.flatMap { String(data: $0, encoding: .utf8) }
        Task { @MainActor in
            guard !self.stopped else { return }
            self.onCloseCode?(closeCode, text)
        }
    }

    nonisolated func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let error else { return }
        Task { @MainActor in self.fail(error) }
    }
}
