import Cocoa
import FlutterMacOS

class MainFlutterWindow: NSWindow {
  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    self.contentViewController = flutterViewController
    // App/window name (the internal Flutter/Rust package slug is still
    // tascam_manager / rust_lib_tascam_manager — not user-visible).
    self.title = "Takeup"
    // Default to a console-friendly size (fits the full channel row at 900 wide).
    self.setContentSize(NSSize(width: 900, height: 780))
    self.center()

    RegisterGeneratedPlugins(registry: flutterViewController)

    super.awakeFromNib()
  }
}
