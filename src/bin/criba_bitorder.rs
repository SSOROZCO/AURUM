#[path = "../criba.rs"]
mod criba;
use criba::Criba;

fn main() {
    // bytes pseudoaleatorios deterministas, 4 millones
    let mut state = 0x12345678u32;
    let mut bytes = Vec::with_capacity(4_000_000);
    for _ in 0..4_000_000 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        bytes.push((state >> 24) as u8);
    }
    for &sr in &[2822400usize, 5644800, 11289600] {
        let mut a = Criba::new(sr, false);
        let mut b = Criba::new(sr, true);
        let (mut n, mut diff) = (0usize, 0usize);
        let mut maxd = 0.0f32;
        for &byte in &bytes {
            let x = a.push_byte(byte);
            let y = b.push_byte(byte.reverse_bits());
            match (x, y) {
                (Some(u), Some(v)) => {
                    n += 1;
                    if u.to_bits() != v.to_bits() {
                        diff += 1;
                    }
                    if (u - v).abs() > maxd {
                        maxd = (u - v).abs();
                    }
                }
                (None, None) => {}
                _ => {
                    println!("DSD{}: desalineacion de salida", sr / 44100);
                    return;
                }
            }
        }
        println!(
            "DSD{:>3}: {} muestras, {} distintas, diferencia maxima {}",
            sr / 44100,
            n,
            diff,
            maxd
        );
    }
}
