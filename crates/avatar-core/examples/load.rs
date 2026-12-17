fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../characters")
        .canonicalize()
        .expect("characters root");
    for step in ["character.json", "registration/expression-atlas.json", "rig/face.json", "animation/smooth.json", "outputs"] {
        let path = root.join("example").join(step);
        println!("{step}: exists={}", path.exists());
    }
}
