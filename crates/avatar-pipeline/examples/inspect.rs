use avatar_pipeline::sequence::load_registered_cells;
fn main() {
    let cells = load_registered_cells(std::path::Path::new(&std::env::args().nth(1).unwrap())).unwrap();
    for index in [0usize, 9, 11] {
        println!("cell {index} center {:?}", cells[index].get_pixel(320, 320));
        println!("cell {index} upper  {:?}", cells[index].get_pixel(320, 200));
    }
}
