#[path = "../criba.rs"]
mod criba;
use criba::Criba;
fn main() {
    for (sr, name) in [
        (2822400, "DSD64"),
        (5644800, "DSD128"),
        (11289600, "DSD256"),
        (22579200, "DSD512"),
    ] {
        for byte in [0xFFu8, 0x00] {
            let mut c = Criba::new(sr, false);
            let mut last = 0.0f32;
            let mut n = 0usize;
            for _ in 0..200_000 {
                if let Some(v) = c.push_byte(byte) {
                    last = v;
                    n += 1;
                }
            }
            println!("{name} byte {byte:#04X}: {n} muestras, salida final {last:.4}");
        }
    }
}
