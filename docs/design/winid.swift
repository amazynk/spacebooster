import CoreGraphics
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String: Any]]
for w in list { if let n = w["kCGWindowName"] as? String, n.contains(CommandLine.arguments[1]) { print(w["kCGWindowNumber"]!); break } }
