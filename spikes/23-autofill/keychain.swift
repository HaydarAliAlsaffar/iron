// Spike 23 S1: a legacy login-keychain item from an ad-hoc app. See docs/SPIKES.md section 23.
// Usage: s23 <mode> <service>. Modes: write, read, update, acl, dp, delete.
// User interaction is turned off for this process first, so no Keychain prompt can ever show:
// a read that would need one fails with errSecInteractionNotAllowed (-25308) instead.
// Only the spike's own item (a random service name) is touched. The value is a fixture string.
import Foundation
import Security

let BUILD = "__BUILD__" // replaced per build, so build A and build B have different code hashes
let args = CommandLine.arguments
guard args.count == 3, args[2].hasPrefix("Iron Autofill spike23-") else {
    print("usage: s23 <mode> 'Iron Autofill spike23-<random>'")
    exit(2)
}
let mode = args[1], svc = args[2], acct = "spike"
SecKeychainSetUserInteractionAllowed(false)
// If this setting is wider than the process, it must not stay off: put it back at every exit.
atexit { SecKeychainSetUserInteractionAllowed(true) }

func base() -> [String: Any] {
    [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: svc, kSecAttrAccount as String: acct, kSecUseAuthenticationUI as String: kSecUseAuthenticationUIFail]
}

func read() -> (OSStatus, String?) {
    var q = base()
    q[kSecReturnData as String] = true
    q[kSecMatchLimit as String] = kSecMatchLimitOne
    var out: CFTypeRef?
    let st = SecItemCopyMatching(q as CFDictionary, &out)
    return (st, (out as? Data).flatMap { String(data: $0, encoding: .utf8) })
}

func say(_ what: String, _ st: OSStatus, _ extra: String = "") {
    let msg = (SecCopyErrorMessageString(st, nil) as String?) ?? ""
    print("build \(BUILD) \(mode): \(what) status \(st) (\(msg)) \(extra)")
}

switch mode {
case "write":
    var a = base()
    a[kSecValueData as String] = "fixture-v1".data(using: .utf8)!
    a[kSecAttrLabel as String] = svc
    say("add", SecItemAdd(a as CFDictionary, nil))
    let (st, v) = read()
    say("read back", st, "value \(v == "fixture-v1" ? "matches v1" : "MISMATCH \(v ?? "nil")")")
    let up = SecItemUpdate(base() as CFDictionary, [kSecValueData as String: "fixture-v2".data(using: .utf8)!] as CFDictionary)
    say("update", up)
    let (st2, v2) = read()
    say("read after update", st2, "value \(v2 == "fixture-v2" ? "matches v2" : "MISMATCH \(v2 ?? "nil")")")
case "read":
    let t = Date()
    let (st, v) = read()
    say("read", st, "data returned \(v != nil) in \(Int(Date().timeIntervalSince(t) * 1000)) ms")
case "update":
    let up = SecItemUpdate(base() as CFDictionary, [kSecValueData as String: "fixture-b".data(using: .utf8)!] as CFDictionary)
    say("update", up)
case "acl":
    var q = base()
    q[kSecReturnRef as String] = true
    var ref: CFTypeRef?
    let st = SecItemCopyMatching(q as CFDictionary, &ref)
    say("ref", st)
    guard st == errSecSuccess, let item = ref else { exit(1) }
    var access: SecAccess?
    say("copy access", SecKeychainItemCopyAccess(item as! SecKeychainItem, &access))
    guard let acc = access else { exit(1) }
    var list: CFArray?
    SecAccessCopyACLList(acc, &list)
    for (i, acl) in ((list as? [SecACL]) ?? []).enumerated() {
        var auths = SecACLCopyAuthorizations(acl) as? [String] ?? []
        auths = auths.map { $0.replacingOccurrences(of: "ACLAuthorization", with: "") }
        var apps: CFArray?
        var desc: CFString?
        var sel = SecKeychainPromptSelector()
        SecACLCopyContents(acl, &apps, &desc, &sel)
        var who = "any application"
        if let a = apps as? [SecTrustedApplication] {
            who = a.isEmpty ? "no application (always asks)" : a.map { app -> String in
                var d: CFData?
                SecTrustedApplicationCopyData(app, &d)
                return (d as Data?).flatMap { String(data: $0, encoding: .utf8)?.trimmingCharacters(in: CharacterSet(charactersIn: "\0")) } ?? "?"
            }.joined(separator: ", ")
        }
        var d = (desc as String?) ?? ""
        // The partition list is a hex-encoded plist in the description.
        if auths.contains("PartitionID"), let data = Data(hexString: d),
           let pl = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] {
            d = "partitions \(pl["Partitions"] ?? "?")"
        } else if d == svc {
            d = "(the item label)"
        }
        print("acl \(i): \(auths.joined(separator: " ")) | apps: \(who) | \(d)")
    }
case "dp":
    var a = base()
    a[kSecAttrService as String] = svc + "-dp"
    a[kSecValueData as String] = "fixture-dp".data(using: .utf8)!
    a[kSecUseDataProtectionKeychain as String] = true
    let st = SecItemAdd(a as CFDictionary, nil)
    say("data-protection add", st)
    if st == errSecSuccess {
        var d = base()
        d[kSecAttrService as String] = svc + "-dp"
        d[kSecUseDataProtectionKeychain as String] = true
        say("data-protection cleanup delete", SecItemDelete(d as CFDictionary))
    }
case "delete":
    say("delete", SecItemDelete(base() as CFDictionary))
    say("read after delete", read().0)
default:
    print("unknown mode")
    exit(2)
}

extension Data {
    init?(hexString s: String) {
        var out = Data()
        var it = s.makeIterator()
        while let a = it.next() {
            guard let b = it.next(), let v = UInt8(String([a, b]), radix: 16) else { return nil }
            out.append(v)
        }
        self = out
    }
}
