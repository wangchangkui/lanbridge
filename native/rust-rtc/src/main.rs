fn main() {
    if let Err(err) = lanbridge_rtc_lib::run_standalone_cli() {
        eprintln!("[lanbridge-rtc] error: {err}");
        std::process::exit(1);
    }
}
