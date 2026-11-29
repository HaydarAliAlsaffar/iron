import Foundation
import WebKit

let fm = FileManager.default
let out = URL(fileURLWithPath: "out", isDirectory: true)
let temporary = fm.temporaryDirectory.appendingPathComponent("blocking-spike-\(UUID().uuidString)", isDirectory: true)
try fm.createDirectory(at: temporary, withIntermediateDirectories: true)
defer { try? fm.removeItem(at: temporary) }
guard let store = WKContentRuleListStore(url: temporary) else {
    fputs("Could not create WebKit rule list store\n", stderr)
    exit(1)
}
let files = try fm.contentsOfDirectory(at: out, includingPropertiesForKeys: nil)
    .filter { $0.lastPathComponent.range(of: #"^rules-\d+\.json$"#, options: .regularExpression) != nil }
    .sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
if files.isEmpty {
    fputs("No rule chunks found in out/\n", stderr)
    exit(1)
}
var total = 0
var successes = 0
let overall = Date()
for file in files {
    let data = try Data(contentsOf: file)
    guard let rules = try JSONSerialization.jsonObject(with: data) as? [Any],
          let json = String(data: data, encoding: .utf8) else {
        fputs("Invalid JSON array: \(file.lastPathComponent)\n", stderr)
        exit(1)
    }
    total += rules.count
    let start = Date()
    var done = false
    var result = ""
    store.compileContentRuleList(forIdentifier: file.lastPathComponent, encodedContentRuleList: json) { list, error in
        if let error = error {
            result = "error: \(String(reflecting: error))"
        } else if list != nil {
            result = "success"
            successes += 1
        } else {
            result = "error: WebKit returned neither a list nor an error"
        }
        done = true
    }
    while !done && Date().timeIntervalSince(start) < 300 {
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
    }
    if !done { result = "error: WebKit completion timed out after 300 seconds" }
    let ms = Int(Date().timeIntervalSince(start) * 1000)
    print("\(file.lastPathComponent): rules=\(rules.count) time=\(ms) ms \(result)")
    if !done { break }
}
print("Total: rules=\(total) chunks=\(files.count) success=\(successes) time=\(Int(Date().timeIntervalSince(overall) * 1000)) ms")
