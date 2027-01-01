//! Access を ACE で読んで sqlite3 に写す(試験用。配らない)。`pt_access <Access> <sqlite3>`
use pt_biz::table_bring::{Converter, Tool};
use std::path::PathBuf;

fn main() {
    let a: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    match Tool::new(Converter::default()).read_ace(a[1].parent().expect("置き場所"), &a[0], &a[1]) {
        Ok(engine) => println!("{engine}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
