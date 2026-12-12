// Stubs of the types that OneUpdatesLauncher.swift takes from NitroModules, React and the generated Nitro
// code, for a type check on the host (tools/ota-patch-check.sh). Only the members that the launcher uses,
// with the signatures of react-native-nitro-modules and of One's generated Swift.
import Foundation

public final class Promise<T> {
  public init() {}
  public func resolve(withResult result: T) {}
  public func reject(withError error: Error) {}
  public static func rejected(withError error: Error) -> Promise { Promise() }
}

extension Promise where T == Void {
  public func resolve() {}
}

public enum RuntimeError: Error {
  case error(withMessage: String)
}

func RCTTriggerReloadCommandListeners(_ reason: String) {}

enum OneUpdatesCheckType { case none, available }
enum OneUpdatesFetchType { case none, fetched }

struct OneUpdatesCheckResult {
  init(type: OneUpdatesCheckType, manifestJson: String?) {}
}

struct OneUpdatesFetchResult {
  init(type: OneUpdatesFetchType, manifestJson: String?) {}
}
