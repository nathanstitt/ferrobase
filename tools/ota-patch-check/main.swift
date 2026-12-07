// The host proof of the pure block of the patched OneUpdatesLauncher.swift. tools/ota-patch-check.sh
// compiles this file with the lines between the two pure markers, and runs it with ota-vectors.json.
// It calls each function of FerrobaseOta with the inputs of each vector, and stops at the first difference.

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

func number(_ value: Any?, _ name: String) -> Double {
  guard let value = value as? NSNumber else { fail("\(name) is not a number") }
  return value.doubleValue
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

guard CommandLine.arguments.count == 2 else { fail("usage: ota-patch-check <ota-vectors.json>") }
let path = CommandLine.arguments[1]
guard let raw = FileManager.default.contents(atPath: path) else { fail("cannot read \(path)") }
guard let parsed = try? JSONSerialization.jsonObject(with: raw) else { fail("\(path) is not JSON") }
let root = object(parsed, "the vectors file")
var count = 0

func check(_ group: String, _ name: String, _ got: String, _ expected: String) {
  if got != expected {
    fail("\(group) vector \"\(name)\": got \(got.debugDescription), expected \(expected.debugDescription)")
  }
  count += 1
}

for entry in list(root["updateId"], "updateId") {
  let vector = object(entry, "an updateId vector")
  let name = text(vector["name"], "name")
  let assets = list(vector["assets"], "\(name).assets").map { item -> (path: String, hash: String) in
    let asset = object(item, "\(name).assets[]")
    return (path: text(asset["path"], "\(name).path"), hash: text(asset["hash"], "\(name).hash"))
  }
  let got = FerrobaseOta.updateId(
    runtimeVersion: text(vector["runtimeVersion"], "\(name).runtimeVersion"),
    launchHash: text(vector["launchHash"], "\(name).launchHash"), assets: assets)
  check("updateId", name, got, text(vector["id"], "\(name).id"))
}

for entry in list(root["refusal"], "refusal") {
  let vector = object(entry, "a refusal vector")
  let name = text(vector["name"], "name")
  guard let body = Data(base64Encoded: text(vector["bodyBase64"], "\(name).bodyBase64")) else {
    fail("\(name).bodyBase64 is not base64")
  }
  let got = FerrobaseOta.refusalMessage(status: Int(number(vector["status"], "\(name).status")), body: body)
  check("refusal", name, got, text(vector["message"], "\(name).message"))
}

for entry in list(root["bytecodeVersion"], "bytecodeVersion") {
  let vector = object(entry, "a bytecodeVersion vector")
  let name = text(vector["name"], "name")
  let got = FerrobaseOta.bytecodeVersion(of: bytes(hex: text(vector["hex"], "\(name).hex"), name))
  let expected = vector["version"] is NSNull ? nil : UInt32(number(vector["version"], "\(name).version"))
  check("bytecodeVersion", name, got.map(String.init) ?? "nil", expected.map(String.init) ?? "nil")
}

for entry in list(root["prune"], "prune") {
  let vector = object(entry, "a prune vector")
  let name = text(vector["name"], "name")
  let refused = list(vector["list"], "\(name).list").map { item -> FerrobaseRefused in
    let refusal = object(item, "\(name).list[]")
    return FerrobaseRefused(
      id: text(refusal["id"], "\(name).id"), at: number(refusal["at"], "\(name).at"),
      reason: text(refusal["reason"], "\(name).reason"))
  }
  let got = FerrobaseOta.pruneRefused(refused, now: number(vector["now"], "\(name).now")).map(\.id)
  let expected = list(vector["kept"], "\(name).kept").map { text($0, "\(name).kept[]") }
  check("prune", name, got.joined(separator: ","), expected.joined(separator: ","))
}

if count == 0 { fail("no vector ran") }
print("swift: \(count) vectors ok")
