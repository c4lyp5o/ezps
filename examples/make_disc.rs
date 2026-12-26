//! `make_disc OUT.bin FILE...`: a disc image with these files in its root.
//! Name the program PSX.EXE, or add a SYSTEM.CNF.

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("make_disc OUT.bin FILE...");
    let files: Vec<(String, Vec<u8>)> = args
        .map(|p| {
            let name = std::path::Path::new(&p).file_name().unwrap().to_string_lossy().to_ascii_uppercase();
            (name + ";1", std::fs::read(&p).expect(&p))
        })
        .collect();
    let files: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    std::fs::write(&out, ezps::disc::image(&files)).expect(&out);
}
