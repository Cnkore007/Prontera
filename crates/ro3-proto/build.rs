use std::path::{Path, PathBuf};

fn main() {
    let proto_root = Path::new("proto").to_path_buf();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&proto_root)
        .expect("read proto dir")
        .map(|e| e.expect("proto entry").path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("proto"))
        .collect();
    files.sort();
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
    }

    let protoc = protoc_bin_vendored::protoc_bin_path().expect("vendored protoc");
    std::env::set_var("PROTOC", protoc);

    prost_build::Config::new()
        .compile_protos(&files, &[proto_root])
        .expect("compile RO3 protobuf definitions");
}
