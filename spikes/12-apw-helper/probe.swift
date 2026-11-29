// Spike 12 probe: three read-only commands. No prompts, no windows.
//   probe winlist <pid>...        windows owned by those pids (all spaces)
//   probe crx <file> <ext-id>     verify a CRX3 signature with Security.framework
//   probe la                      LocalAuthentication canEvaluatePolicy only
import Foundation
import CoreGraphics
import Security
import CryptoKit
import LocalAuthentication

func out(_ s: String) { print(s); fflush(stdout) }

// ---- winlist ----
func winlist(_ pids: [Int32]) {
    let info = (CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]]) ?? []
    var n = 0, onscreen = 0
    for w in info {
        guard let pid = w[kCGWindowOwnerPID as String] as? Int32, pids.contains(pid) else { continue }
        n += 1
        let on = (w[kCGWindowIsOnscreen as String] as? Bool) ?? false
        if on { onscreen += 1 }
        let b = w[kCGWindowBounds as String] as? [String: Any] ?? [:]
        out("  window pid=\(pid) layer=\(w[kCGWindowLayer as String] ?? "?") onscreen=\(on) w=\(b["Width"] ?? "?") h=\(b["Height"] ?? "?")")
    }
    out("windows=\(n) onscreen=\(onscreen)")
}

// ---- crx ----
func varint(_ d: [UInt8], _ i: inout Int) -> Int {
    var v = 0, s = 0
    while i < d.count { let b = Int(d[i]); i += 1; v |= (b & 0x7f) << s; if b & 0x80 == 0 { break }; s += 7 }
    return v
}
func fields(_ d: [UInt8]) -> [(Int, [UInt8])] {  // length-delimited fields only
    var i = 0, r: [(Int, [UInt8])] = []
    while i < d.count {
        let tag = varint(d, &i), f = tag >> 3, w = tag & 7
        if w == 2 { let l = varint(d, &i); if i + l > d.count { break }; r.append((f, Array(d[i..<i + l]))); i += l }
        else if w == 0 { _ = varint(d, &i) } else if w == 1 { i += 8 } else if w == 5 { i += 4 } else { break }
    }
    return r
}
func extId(_ key: [UInt8]) -> String {
    let h = SHA256.hash(data: Data(key)).prefix(16)
    return String(h.map { b in [Character(UnicodeScalar(97 + (b >> 4))), Character(UnicodeScalar(97 + (b & 15)))] }.flatMap { $0 })
}
func le32(_ n: Int) -> [UInt8] { (0..<4).map { UInt8((n >> (8 * $0)) & 255) } }

func crx(_ path: String, _ want: String) {
    guard let data = FileManager.default.contents(atPath: path) else { out("crx FAIL cannot read"); return }
    let d = [UInt8](data)
    guard d.count > 12, Array(d[0..<4]) == Array("Cr24".utf8), d[4] == 3 else { out("crx FAIL not CRX3"); return }
    let hl = Int(d[8]) | Int(d[9]) << 8 | Int(d[10]) << 16 | Int(d[11]) << 24
    let header = Array(d[12..<12 + hl]), body = Array(d[(12 + hl)...])
    var signedData: [UInt8] = [], proofs: [(String, [UInt8], [UInt8])] = []
    for (f, v) in fields(header) {
        if f == 10000 { signedData = v }
        if f == 2 || f == 3 {
            var pk: [UInt8] = [], sig: [UInt8] = []
            for (g, x) in fields(v) { if g == 1 { pk = x } else if g == 2 { sig = x } }
            proofs.append((f == 2 ? "rsa" : "ecdsa", pk, sig))
        }
    }
    let crxId = fields(signedData).first { $0.0 == 1 }?.1 ?? []
    let idFromCrx = String(crxId.flatMap { b in [Character(UnicodeScalar(97 + (b >> 4))), Character(UnicodeScalar(97 + (b & 15)))] })
    let msg = Array("CRX3 SignedData".utf8) + [0] + le32(signedData.count) + signedData + body
    out("crx: zip=\(body.count) bytes, header=\(hl) bytes, proofs=\(proofs.count), crx_id=\(idFromCrx)")
    var good = false
    for (kind, pk, sig) in proofs {
        let id = extId(pk)
        var ok = false, note = ""
        var keyBytes = pk, alg = SecKeyAlgorithm.rsaSignatureMessagePKCS1v15SHA256
        var attrs: [String: Any] = [kSecAttrKeyClass as String: kSecAttrKeyClassPublic]
        if kind == "rsa" {
            attrs[kSecAttrKeyType as String] = kSecAttrKeyTypeRSA
            if pk.count > 24, pk[0] == 0x30 { keyBytes = Array(pk[24...]) }  // strip SPKI header (2048-bit RSA)
        } else {
            attrs[kSecAttrKeyType as String] = kSecAttrKeyTypeECSECPrimeRandom
            alg = .ecdsaSignatureMessageX962SHA256
            keyBytes = Array(pk.suffix(65))  // uncompressed point at the end of the SPKI
        }
        var err: Unmanaged<CFError>?
        if let key = SecKeyCreateWithData(Data(keyBytes) as CFData, attrs as CFDictionary, &err) {
            var e2: Unmanaged<CFError>?
            ok = SecKeyVerifySignature(key, alg, Data(msg) as CFData, Data(sig) as CFData, &e2)
            if !ok { note = " (\(e2?.takeRetainedValue().localizedDescription ?? "bad signature"))" }
        } else { note = " (key: \(err?.takeRetainedValue().localizedDescription ?? "?"))" }
        out("  proof \(kind): key->id \(id) verify=\(ok ? "OK" : "FAIL")\(note)")
        if ok && id == want && id == idFromCrx { good = true }
    }
    out(good ? "crx PASS signed by the key that is extension \(want)" : "crx FAIL no verified proof maps to \(want)")
}

// ---- la ----
func la() {
    for (name, pol) in [("biometrics", LAPolicy.deviceOwnerAuthenticationWithBiometrics), ("owner(password ok)", .deviceOwnerAuthentication)] {
        let c = LAContext()
        var e: NSError?
        let ok = c.canEvaluatePolicy(pol, error: &e)
        out("la \(name): can=\(ok) biometryType=\(c.biometryType.rawValue) error=\(e.map { "\($0.domain) \($0.code)" } ?? "none")")
    }
}

let a = CommandLine.arguments
switch a.count > 1 ? a[1] : "" {
case "winlist": winlist(a.dropFirst(2).compactMap { Int32($0) })
case "crx" where a.count >= 4: crx(a[2], a[3])
case "la": la()
default: out("usage: probe winlist <pid>... | crx <file> <id> | la"); exit(2)
}
