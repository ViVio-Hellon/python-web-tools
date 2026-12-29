//! 窓を持たない入口。中身は配る exe と同じ `pt_core::cli::run`(通し試験用。配らない)
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(pt_core::cli::run(&args, None));
}
