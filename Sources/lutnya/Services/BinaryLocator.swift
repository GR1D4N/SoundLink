import Foundation

enum BinaryLocator {
    static func locate(_ name: String) -> URL? {
        var candidates: [URL] = []
        if let res = Bundle.main.resourceURL {
            candidates.append(res.appendingPathComponent("bin/\(name)"))
            candidates.append(res.appendingPathComponent(name))
        }
        candidates.append(contentsOf: [
            URL(fileURLWithPath: "/opt/homebrew/bin/\(name)"),
            URL(fileURLWithPath: "/usr/local/bin/\(name)"),
            URL(fileURLWithPath: "/usr/bin/\(name)"),
            URL(fileURLWithPath: NSHomeDirectory() + "/.local/bin/\(name)"),
            URL(fileURLWithPath: NSHomeDirectory() + "/.cargo/bin/\(name)")
        ])
        for candidate in candidates where FileManager.default.isExecutableFile(atPath: candidate.path) {
            return candidate
        }
        return nil
    }

    static func ytDlp() throws -> URL {
        guard let url = locate("yt-dlp") else { throw ExtractError.missingTool("yt-dlp") }
        return url
    }
}
