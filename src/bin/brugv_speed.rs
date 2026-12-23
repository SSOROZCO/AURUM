#[path = "../brugv.rs"]
mod brugv;
use rodio::Source;
use std::num::NonZero;
use std::time::{Duration, Instant};

struct Saw { n: u32, rate: u32 }
impl Iterator for Saw {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        self.n = self.n.wrapping_add(1);
        Some(((self.n % 200) as f32 / 100.0 - 1.0) * 0.5)
    }
}
impl Source for Saw {
    fn current_span_len(&self) -> Option<usize> { None }
    fn channels(&self) -> NonZero<u16> { NonZero::new(2).unwrap() }
    fn sample_rate(&self) -> NonZero<u32> { NonZero::new(self.rate).unwrap() }
    fn total_duration(&self) -> Option<Duration> { None }
}

fn main() {
    for &(fin, fout) in &[(44100u32, 48000u32), (44100, 352800), (44100, 384000), (96000, 384000)] {
        let t0 = Instant::now();
        let mut s = brugv::BrugvSource::new(Saw { n: 0, rate: fin }, fout);
        let setup = t0.elapsed();
        let n = fout as usize * 2 * 30;
        let t = Instant::now();
        let mut acc = 0.0f32;
        for _ in 0..n { acc += s.next().unwrap(); }
        let dt = t.elapsed().as_secs_f64();
        println!("{fin} -> {fout}: tabla {:.1} ms; 30 s de audio en {:.2} s = {:.0}x tiempo real (acc {acc:.1})",
                 setup.as_secs_f64() * 1e3, dt, 30.0 / dt);
    }
}
