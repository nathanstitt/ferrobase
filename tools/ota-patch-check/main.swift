// The host proof of the pure block of the patched OneUpdatesLauncher.swift. tools/ota-patch-check.sh
// compiles this file with the lines between the two pure markers, and runs it with ota-vectors.json.
// It calls each function of FerrobaseOta with the inputs of each vector, and stops at the first difference.
// Each group of the file must be known and must have at least one vector.

import Foundation

func fail(_ text: String) -> Never {
  FileHandle.standardError.write(Data("error: \(text)\n".utf8))
  exit(1)
}

func object(_ value: Any?, _ name: String) -> [String: Any] {
  guard let value = value as? [String: Any] else { fail("\(name) is not an object") }
  return value
}

func list(_ value: Any?, _ name: String) -> [Any] {
  guard let value = value as? [Any] else { fail("\(name) is not a list") }
  return value
}

func text(_ value: Any?, _ name: String) -> String {
  guard let value = value as? String else { fail("\(name) is not a text") }
  return value
}

func optionalText(_ value: Any?, _ name: String) -> String? {
  value is NSNull ? nil : text(value, name)
}

func number(_ value: Any?, _ name: String) -> Double {
  guard let value = value as? NSNumber else { fail("\(name) is not a number") }
  return value.doubleValue
}

func flag(_ value: Any?, _ name: String) -> Bool {
  guard let value = value as? Bool else { fail("\(name) is not a boolean") }
  return value
}

func bytes(hex: String, _ name: String) -> Data {
  var data = Data()
  var index = hex.startIndex
  while index < hex.endIndex {
    let next = hex.index(index, offsetBy: 2, limitedBy: hex.endIndex) ?? hex.endIndex
    guard let byte = UInt8(hex[index..<next], radix: 16) else { fail("\(name): bad hex") }
    data.append(byte)
    index = next
  }
  return data
}

// parts: [{"text": t, "repeat": n}] or [{"hex": h}], joined.
func parts(_ value: Any?, _ name: String) -> Data {
  var data = Data()
  for item in list(value, name) {
    let part = object(item, "\(name)[]")
    if let hex = part["hex"] {
      data.append(bytes(hex: text(hex, "\(name).hex"), name))
    } else {
      let repeatCount = part["repeat"].map { Int(number($0, "\(name).repeat")) } ?? 1
      data.append(Data(String(repeating: text(part["text"], "\(name).text"), count: repeatCount).utf8))
    }
  }
  return data
}

func optionalParts(_ value: Any?, _ name: String) -> String? {
  value is NSNull ? nil : String(decoding: parts(value, name), as: UTF8.self)
}

func assets(_ value: Any?, _ name: String) -> [(path: String, hash: String)] {
  list(value, name).map { item in
    let asset = object(item, "\(name)[]")
    return (path: text(asset["path"], "\(name).path"), hash: text(asset["hash"], "\(name).hash"))
  }
}

// an asset with "pathJson" in place of "path": the JSON text of the path, read by the JSON reader of
// the launcher (JSONDecoder). nil when that reader refuses it: the manifest is then unusable.
func manifestAssets(_ value: Any?, _ name: String) -> [(path: String, hash: String)]? {
  var out: [(path: String, hash: String)] = []
  for item in list(value, name) {
    let asset = object(item, "\(name)[]")
    let hash = text(asset["hash"], "\(name).hash")
    if let json = asset["pathJson"] {
      let source = Data("[\(text(json, "\(name).pathJson"))]".utf8)
      guard let decoded = try? JSONDecoder().decode([String].self, from: source), decoded.count == 1
      else { return nil }
      out.append((path: decoded[0], hash: hash))
    } else {
      out.append((path: text(asset["path"], "\(name).path"), hash: hash))
    }
  }
  return out
}

func show(_ value: String?) -> String { value.map { $0.debugDescription } ?? "nil" }

guard CommandLine.arguments.count == 2 else { fail("usage: ota-patch-check <ota-vectors.json>") }
let path = CommandLine.arguments[1]
guard let raw = FileManager.default.contents(atPath: path) else { fail("cannot read \(path)") }
guard let parsed = try? JSONSerialization.jsonObject(with: raw) else { fail("\(path) is not JSON") }
let root = object(parsed, "the vectors file")
let groupNames = [
  "updateId", "manifest", "refusal", "badUpdate", "bytecodeVersion", "prune", "utf8", "updatesUrl",
  "state", "selection", "answer", "staging",
]
for name in root.keys where !groupNames.contains(name) { fail("unknown group \"\(name)\"") }
var count = 0

func check(_ group: String, _ name: String, _ got: String?, _ expected: String?) {
  if got != expected {
    fail("\(group) vector \"\(name)\": got \(show(got)), expected \(show(expected))")
  }
  count += 1
}

func vectors(_ group: String) -> [(name: String, vector: [String: Any])] {
  let items = list(root[group], group)
  if items.isEmpty { fail("the group \"\(group)\" has no vector") }
  return items.map { item in
    let vector = object(item, "a \(group) vector")
    return (name: text(vector["name"], "\(group).name"), vector: vector)
  }
}

for (name, v) in vectors("updateId") {
  let got = FerrobaseOta.updateId(
    runtimeVersion: text(v["runtimeVersion"], name), launchHash: text(v["launchHash"], name),
    assets: assets(v["assets"], name))
  check("updateId", name, got, text(v["id"], name))
}

for (name, v) in vectors("manifest") {
  let verdict =
    manifestAssets(v["assets"], name).map {
      FerrobaseOta.manifestVerdict(
        id: text(v["id"], name), runtimeVersion: text(v["runtimeVersion"], name),
        launchHash: text(v["launchHash"], name), assets: $0,
        binaryRuntimeVersion: text(v["binaryRuntimeVersion"], name))
    } ?? "unusable"
  // "swiftVerdict": the verdict of this platform when it differs (its JSON reader refuses the text).
  let expected = v["swiftVerdict"].map { text($0, name) } ?? text(v["verdict"], name)
  check("manifest", name, verdict, expected)
  check(
    "manifest", "\(name) check", FerrobaseOta.manifestErrorCode(verdict: verdict, call: "check"),
    optionalText(v["checkCode"], name))
  check(
    "manifest", "\(name) fetch", FerrobaseOta.manifestErrorCode(verdict: verdict, call: "fetch"),
    optionalText(v["fetchCode"], name))
}

for (name, v) in vectors("refusal") {
  let got = FerrobaseOta.refusalMessage(
    status: Int(number(v["status"], name)), body: parts(v["body"], "\(name).body"))
  check("refusal", name, got, optionalParts(v["message"], "\(name).message"))
}

for (name, v) in vectors("badUpdate") {
  let reason = String(decoding: parts(v["reason"], "\(name).reason"), as: UTF8.self)
  let got = FerrobaseOta.badUpdateMessage(id: text(v["id"], name), reason: reason)
  check("badUpdate", name, got, optionalParts(v["message"], "\(name).message"))
}

for (name, v) in vectors("bytecodeVersion") {
  let got = FerrobaseOta.bytecodeVersion(of: bytes(hex: text(v["hex"], name), name))
  let expected = v["version"] is NSNull ? nil : UInt32(number(v["version"], name))
  check("bytecodeVersion", name, got.map(String.init), expected.map(String.init))
}

for (name, v) in vectors("prune") {
  let refused = list(v["list"], name).map { item -> FerrobaseRefused in
    let entry = object(item, "\(name).list[]")
    return FerrobaseRefused(
      id: text(entry["id"], name), at: number(entry["at"], name), reason: text(entry["reason"], name))
  }
  let got = FerrobaseOta.pruneRefused(refused, now: number(v["now"], name)).map(\.id)
  let expected = list(v["kept"], name).map { text($0, name) }
  check("prune", name, got.joined(separator: ","), expected.joined(separator: ","))
}

// the text of valid bytes must give the same bytes back. (the vectors give no text: the JSON reader
// of Foundation drops a U+FEFF in a string.)
for (name, v) in vectors("utf8") {
  let data = bytes(hex: text(v["hex"], name), name)
  let got = FerrobaseOta.strictUTF8(data).map { Data($0.utf8) == data ? "valid" : "changed" } ?? "invalid"
  check("utf8", name, got, flag(v["valid"], name) ? "valid" : "invalid")
}

for (name, v) in vectors("updatesUrl") {
  let file = v["fileHex"] is NSNull ? nil : bytes(hex: text(v["fileHex"], name), name)
  let got = FerrobaseOta.updatesURL(
    fileExists: flag(v["exists"], name), file: file, buildTime: optionalText(v["buildTime"], name))
  check("updatesUrl", name, got, optionalText(v["url"], name))
}

for (name, v) in vectors("state") {
  let fields = try? JSONDecoder().decode(FerrobaseStateFields.self, from: Data(text(v["json"], name).utf8))
  check("state", "\(name) valid", String(fields != nil), String(flag(v["valid"], name)))
  guard let fields else { continue }
  check("state", "\(name) selected", fields.selected, optionalText(v["selected"], name))
  check("state", "\(name) previous", fields.previous, optionalText(v["previous"], name))
  let refused = list(v["refused"], name).map { text($0, name) }
  check("state", "\(name) refused", fields.refused.map(\.id).joined(separator: ","), refused.joined(separator: ","))
}

// a sequence of the launcher's decisions: "name" is fetch(), "check" is check(), "staged" is the
// end of a download, "launch" is the selection at a launch.
for (name, v) in vectors("selection") {
  let embeddedId = text(v["embeddedId"], name)
  var running = text(v["running"], name)
  var selection = FerrobaseSelection(
    selected: optionalText(v["selected"], name), previous: optionalText(v["previous"], name))
  for (index, item) in list(v["steps"], name).enumerated() {
    let step = object(item, "\(name).steps[]")
    let label = "\(name) step \(index + 1)"
    switch text(step["op"], label) {
    case "name":
      let (next, action) = FerrobaseOta.afterNamed(
        selection, id: text(step["id"], label), running: running, embeddedId: embeddedId,
        onDisk: flag(step["onDisk"], label))
      selection = next
      check("selection", "\(label) action", action.rawValue, text(step["action"], label))
    case "check":
      let (next, available) = FerrobaseOta.afterChecked(
        selection, id: text(step["id"], label), running: running, embeddedId: embeddedId)
      selection = next
      check("selection", "\(label) result", available ? "available" : "none", text(step["result"], label))
    case "staged":
      selection = FerrobaseOta.select(selection, id: text(step["id"], label), running: running)
    case "launch":
      let candidates = Set(list(step["candidates"], label).map { text($0, label) })
      let (launched, next) = FerrobaseOta.launch(
        selection, candidates: candidates, hasURL: flag(step["hasUrl"], label))
      selection = next
      check("selection", "\(label) launched", launched, optionalText(step["launched"], label))
      running = launched ?? embeddedId
    default:
      fail("\(label): unknown op")
    }
    check("selection", "\(label) selected", selection.selected, optionalText(step["selected"], label))
    check("selection", "\(label) previous", selection.previous, optionalText(step["previous"], label))
  }
}

// the bytes that the launcher reads of a manifest answer at most, and the verdict of a body.
for (name, v) in vectors("answer") {
  let status = Int(number(v["status"], name))
  check("answer", "\(name) limit", String(FerrobaseOta.answerLimit(status: status)), String(Int(number(v["limit"], name))))
  let verdict = FerrobaseOta.bodyVerdict(status: status, count: Int(number(v["count"], name)))
  check("answer", "\(name) verdict", verdict, text(v["verdict"], name))
}

// whether a download that ends is recorded: the manifest URL now must be the one that the fetch read.
for (name, v) in vectors("staging") {
  let keep = FerrobaseOta.keepsFetch(fetchedFrom: text(v["fetchedFrom"], name), now: optionalText(v["now"], name))
  check("staging", "\(name) keep", String(keep), String(flag(v["keep"], name)))
}

if count == 0 { fail("no vector ran") }
print("swift: \(count) checks of \(root.values.map { ($0 as? [Any])?.count ?? 0 }.reduce(0, +)) vectors ok")
