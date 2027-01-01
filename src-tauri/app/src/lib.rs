pub fn x() {}
#[cfg(test)]
mod t {
    #[test]
    fn 読める() {
        let mut env = minijinja::Environment::new();
        env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/templates");
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            match env.add_template_owned(name.clone(), std::fs::read_to_string(&p).unwrap()) {
                Ok(()) => println!("ok {name}"),
                Err(x) => println!("NG {name}: {x:#}"),
            }
        }
    }
}
