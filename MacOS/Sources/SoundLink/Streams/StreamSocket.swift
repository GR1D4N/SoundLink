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
    private var task: URLSessionWebSocketTask?
    private var session: URLSession?
    private var stopped = false

    var onMessage: ((StreamSocketMessage) -> Void)?
    var onStateChange: ((State) -> Void)?

    init?(url: URL) {
        self.url = url
        super.init()
    }

    func start() {
        stopped = false
        let cfg = URLSessionConfiguration.default
        cfg.timeoutIntervalForRequest = 10
        session = URLSession(configuration: cfg, delegate: self, delegateQueue: nil)
        let t = session!.webSocketTask(with: url)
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

    /// Sends one binary audio chunk (broadcaster ingest only).
    func send(data: Data) {
        guard let task else { return }
        task.send(.data(data)) { [weak self] error in
            guard let error, (error as NSError).code != NSURLErrorCancelled else { return }
            Task { @MainActor in self?.fail(error) }
        }
    }

    func finish() {
        stopped = true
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

    nonisolated func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let error else { return }
        Task { @MainActor in self.fail(error) }
    }
}
