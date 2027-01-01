#[path = "../brugv.rs"]
mod brugv;
use std::time::Instant;

struct Saw(u32);
impl Iterator for Saw {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        self.0 = self.0.wrapping_add(1);
        Some(((self.0 % 200) as f32 / 100.0 - 1.0) * 0.5)
    }
}

fn main() {
    for &(fin, fout) in &[
        (44100u32, 48000u32),
        (44100, 352800),
        (44100, 384000),
        (96000, 384000),
    ] {
        let t0 = Instant::now();
        let first = brugv::Core::new(fin, fout);
        let mut cores = [brugv::Core::share_from(&first), first];
        let setup = t0.elapsed();
        let n = fout as usize * 2 * 30;
        let t = Instant::now();
        let mut acc = 0.0f32;
        let (mut saw, mut out) = (Saw(0), 0);
        while out < n {
            // Los dos canales reciben la misma muestra, intercalados.
            let v = saw.next().unwrap();
            for core in &mut cores {
                core.push(v);
                while let Some(s) = core.queue.pop_front() {
                    acc += s;
                    out += 1;
                }
            }
        }
        let dt = t.elapsed().as_secs_f64();
        println!(
            "{fin} -> {fout}: tabla {:.1} ms; 30 s de audio en {:.2} s = {:.0}x tiempo real (acc {acc:.1})",
            setup.as_secs_f64() * 1e3,
            dt,
            30.0 / dt
        );
    }
}
