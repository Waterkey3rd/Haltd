fn main() {
    // Request a bounded operation with tool.request and wait for controller
    // approval before tool.step. This starter performs no hardware operation.
    eprintln!("Ready for an approved tool transaction");
    loop {
        std::thread::park();
    }
}
