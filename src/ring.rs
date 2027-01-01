// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/ring.rs
//! Anillo de un productor y un consumidor, en cuadros intercalados, entre el
//! decodificador y el motor. Sin `unsafe` y sin locks: cada muestra vive en un
//! `AtomicU32` con sus bits tal cual (los `i16` con signo extendido), así que
//! ningún tipo se convierte y todos vuelven exactos.
//!
//! - La capacidad se redondea a la potencia de dos siguiente.
//! - Nada se asigna después de `ring()`.
//! - Un anillo vacío no produce ceros: devuelve cero cuadros.
//! - La generación la sube el productor, que es quien sabe desde qué muestra
//!   el audio es posterior al salto.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::packer::SourceBlock;

/// `epoch` lleva la generación arriba y abajo el cuadro donde empieza, para
/// que el consumidor lea las dos cosas de una.
const POS_BITS: u32 = 48;
const POS_MASK: u64 = (1 << POS_BITS) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleKind {
    S16,
    S24In32,
    S32,
    F32,
}

impl SampleKind {
    pub fn of(block: &SourceBlock<'_>) -> Self {
        match block {
            SourceBlock::S16(_) => Self::S16,
            SourceBlock::S24In32(_) => Self::S24In32,
            SourceBlock::S32(_) => Self::S32,
            SourceBlock::F32(_) => Self::F32,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingError {
    /// Cero cuadros, cero canales o un tamaño que no se puede representar.
    BadSize,
    /// El bloque no es del tipo con que se creó el anillo.
    WrongKind,
    /// El bloque no trae cuadros enteros.
    PartialFrame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Data,
    /// No hay nada todavía: hay que esperar.
    Empty,
    /// No hay nada y no va a haber en esta generación.
    End,
}

#[derive(Debug)]
pub struct Read<'a> {
    pub block: SourceBlock<'a>,
    pub generation: u16,
    pub status: Status,
}

/// Contadores en cuadros, salvo `underruns`, que cuenta lecturas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub written: u64,
    pub read: u64,
    /// Tirados por ser de una generación vieja.
    pub discarded: u64,
    pub underruns: u64,
    pub max_fill: u64,
}

struct Shared {
    data: Box<[AtomicU32]>,
    channels: usize,
    capacity: u64,
    /// Cuadros escritos desde el principio.
    head: AtomicU64,
    /// Cuadros consumidos o descartados.
    tail: AtomicU64,
    epoch: AtomicU64,
    /// Generación terminada más uno; cero es ninguna.
    ended: AtomicU64,
    read: AtomicU64,
    discarded: AtomicU64,
    underruns: AtomicU64,
    max_fill: AtomicU64,
}

impl Shared {
    /// Las celdas a partir de un cuadro, dando la vuelta.
    fn cells_from(&self, frame: u64) -> impl Iterator<Item = &AtomicU32> {
        let start = (frame & (self.capacity - 1)) as usize * self.channels;
        let (low, high) = self.data.split_at(start);
        high.iter().chain(low)
    }

    fn stats(&self) -> Stats {
        Stats {
            written: self.head.load(Ordering::Acquire),
            read: self.read.load(Ordering::Relaxed),
            discarded: self.discarded.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            max_fill: self.max_fill.load(Ordering::Relaxed),
        }
    }
}

/// Búfer de salida del consumidor, con todo el tamaño desde el principio.
enum Scratch {
    S16(Vec<i16>),
    S24In32(Vec<i32>),
    S32(Vec<i32>),
    F32(Vec<f32>),
}

fn load<T>(out: &mut [T], shared: &Shared, frame: u64, from_bits: impl Fn(u32) -> T) {
    for (dst, cell) in out.iter_mut().zip(shared.cells_from(frame)) {
        *dst = from_bits(cell.load(Ordering::Relaxed));
    }
}

fn store<T: Copy>(src: &[T], shared: &Shared, frame: u64, to_bits: impl Fn(T) -> u32) {
    for (&v, cell) in src.iter().zip(shared.cells_from(frame)) {
        cell.store(to_bits(v), Ordering::Relaxed);
    }
}

pub struct Producer {
    shared: Arc<Shared>,
    kind: SampleKind,
    head: u64,
    generation: u16,
    finished: bool,
}

pub struct Consumer {
    shared: Arc<Shared>,
    tail: u64,
    scratch: Scratch,
}

/// Un anillo para un tema: tipo y canales quedan fijos.
pub fn ring(
    kind: SampleKind,
    channels: usize,
    frames: usize,
) -> Result<(Producer, Consumer), RingError> {
    if channels == 0 || frames == 0 {
        return Err(RingError::BadSize);
    }
    let capacity = frames
        .checked_next_power_of_two()
        .ok_or(RingError::BadSize)?;
    let samples = capacity.checked_mul(channels).ok_or(RingError::BadSize)?;
    let shared = Arc::new(Shared {
        data: (0..samples).map(|_| AtomicU32::new(0)).collect(),
        channels,
        capacity: capacity as u64,
        head: AtomicU64::new(0),
        tail: AtomicU64::new(0),
        epoch: AtomicU64::new(0),
        ended: AtomicU64::new(0),
        read: AtomicU64::new(0),
        discarded: AtomicU64::new(0),
        underruns: AtomicU64::new(0),
        max_fill: AtomicU64::new(0),
    });
    let scratch = match kind {
        SampleKind::S16 => Scratch::S16(vec![0; samples]),
        SampleKind::S24In32 => Scratch::S24In32(vec![0; samples]),
        SampleKind::S32 => Scratch::S32(vec![0; samples]),
        SampleKind::F32 => Scratch::F32(vec![0.0; samples]),
    };
    let producer = Producer {
        shared: Arc::clone(&shared),
        kind,
        head: 0,
        generation: 0,
        finished: false,
    };
    let consumer = Consumer {
        shared,
        tail: 0,
        scratch,
    };
    Ok((producer, consumer))
}

impl Producer {
    pub fn capacity(&self) -> usize {
        self.shared.capacity as usize
    }

    /// Escribe lo que entra y dice cuántos cuadros fueron. No bloquea ni pisa
    /// lo que no se leyó. Después de `finish` no entra nada.
    pub fn write(&mut self, block: &SourceBlock<'_>) -> Result<usize, RingError> {
        if SampleKind::of(block) != self.kind {
            return Err(RingError::WrongKind);
        }
        let shared = &*self.shared;
        if block.len() % shared.channels != 0 {
            return Err(RingError::PartialFrame);
        }
        if self.finished {
            return Ok(0);
        }
        let tail = shared.tail.load(Ordering::Acquire);
        let free = shared.capacity - (self.head - tail);
        let frames = (block.len() / shared.channels).min(free as usize);
        let n = frames * shared.channels;
        match *block {
            SourceBlock::S16(s) => store(&s[..n], shared, self.head, |v| v as u32),
            SourceBlock::S24In32(s) | SourceBlock::S32(s) => {
                store(&s[..n], shared, self.head, |v| v as u32)
            }
            SourceBlock::F32(s) => store(&s[..n], shared, self.head, f32::to_bits),
        }
        self.head += frames as u64;
        shared.head.store(self.head, Ordering::Release);
        shared
            .max_fill
            .fetch_max(self.head - tail, Ordering::Relaxed);
        Ok(frames)
    }

    /// Lo escrito hasta acá queda viejo. Se llama tras un salto, antes de
    /// escribir lo nuevo.
    pub fn new_generation(&mut self) -> u16 {
        self.generation = self.generation.wrapping_add(1);
        self.finished = false;
        self.shared.ended.store(0, Ordering::Release);
        let epoch = (u64::from(self.generation) << POS_BITS) | (self.head & POS_MASK);
        self.shared.epoch.store(epoch, Ordering::Release);
        self.generation
    }

    /// Fin del tema: el consumidor deja de esperar cuando vacíe el anillo.
    pub fn finish(&mut self) {
        self.finished = true;
        self.shared
            .ended
            .store(u64::from(self.generation) + 1, Ordering::Release);
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats()
    }
}

impl Consumer {
    pub fn capacity(&self) -> usize {
        self.shared.capacity as usize
    }

    /// Hasta `max_frames` cuadros de la generación actual. Lo viejo se tira
    /// acá, aun con `max_frames` en cero.
    pub fn read(&mut self, max_frames: usize) -> Read<'_> {
        let shared = &*self.shared;
        // El orden importa. `ended` antes que `head`: si se ve el fin, se ven
        // todas sus muestras. `head` antes que `epoch`: si se ven muestras
        // nuevas, se ve su generación y no se mezclan con las viejas.
        let ended = shared.ended.load(Ordering::Acquire);
        let head = shared.head.load(Ordering::Acquire);
        let epoch = shared.epoch.load(Ordering::Acquire);
        let generation = (epoch >> POS_BITS) as u16;
        let floor = epoch & POS_MASK;
        if floor > self.tail {
            shared
                .discarded
                .fetch_add(floor - self.tail, Ordering::Relaxed);
            self.tail = floor;
        }
        let available = head.saturating_sub(self.tail);
        let frames = available.min(max_frames as u64);
        let n = frames as usize * shared.channels;
        let block = match &mut self.scratch {
            Scratch::S16(out) => {
                load(&mut out[..n], shared, self.tail, |b| b as i16);
                SourceBlock::S16(&out[..n])
            }
            Scratch::S24In32(out) => {
                load(&mut out[..n], shared, self.tail, |b| b as i32);
                SourceBlock::S24In32(&out[..n])
            }
            Scratch::S32(out) => {
                load(&mut out[..n], shared, self.tail, |b| b as i32);
                SourceBlock::S32(&out[..n])
            }
            Scratch::F32(out) => {
                load(&mut out[..n], shared, self.tail, f32::from_bits);
                SourceBlock::F32(&out[..n])
            }
        };
        self.tail += frames;
        shared.tail.store(self.tail, Ordering::Release);
        shared.read.fetch_add(frames, Ordering::Relaxed);
        let status = if frames > 0 {
            Status::Data
        } else if available == 0 && ended == u64::from(generation) + 1 {
            Status::End
        } else {
            if available == 0 && max_frames > 0 {
                shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
            Status::Empty
        };
        Read {
            block,
            generation,
            status,
        }
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cuadros estéreo numerados: izquierda `n`, derecha `-n`.
    fn frames(from: i32, count: i32) -> Vec<i32> {
        (from..from + count).flat_map(|n| [n, -n]).collect()
    }

    fn values(block: SourceBlock<'_>) -> Vec<i32> {
        match block {
            SourceBlock::S16(s) => s.iter().map(|&v| i32::from(v)).collect(),
            SourceBlock::S24In32(s) | SourceBlock::S32(s) => s.to_vec(),
            SourceBlock::F32(s) => s.iter().map(|&v| v.to_bits() as i32).collect(),
        }
    }

    fn stereo(capacity: usize) -> (Producer, Consumer) {
        ring(SampleKind::S32, 2, capacity).unwrap()
    }

    fn put(p: &mut Producer, data: &[i32]) -> usize {
        p.write(&SourceBlock::S32(data)).unwrap()
    }

    #[test]
    fn wraps_around_many_times_with_exact_data() {
        let (mut p, mut c) = stereo(8);
        for i in 0..100 {
            assert_eq!(put(&mut p, &frames(i * 5, 5)), 5);
            assert_eq!(values(c.read(8).block), frames(i * 5, 5));
        }
    }

    #[test]
    fn a_write_that_does_not_fit_is_partial_and_overwrites_nothing() {
        let (mut p, mut c) = stereo(5);
        assert_eq!(p.capacity(), 8);
        assert_eq!(put(&mut p, &frames(0, 6)), 6);
        assert_eq!(put(&mut p, &frames(6, 6)), 2);
        assert_eq!(put(&mut p, &frames(100, 1)), 0);
        assert_eq!(values(c.read(100).block), frames(0, 8));
    }

    #[test]
    fn a_partial_read_returns_what_there_is() {
        let (mut p, mut c) = stereo(8);
        put(&mut p, &frames(0, 5));
        assert_eq!(values(c.read(2).block), frames(0, 2));
        let rest = c.read(8);
        assert_eq!(rest.status, Status::Data);
        assert_eq!(values(rest.block), frames(2, 3));
    }

    #[test]
    fn empty_is_not_the_end() {
        let (mut p, mut c) = stereo(8);
        let dry = c.read(4);
        assert_eq!((dry.status, dry.block.len()), (Status::Empty, 0));
        put(&mut p, &frames(0, 2));
        p.finish();
        assert_eq!(put(&mut p, &frames(2, 1)), 0);
        assert_eq!(c.read(8).status, Status::Data);
        for _ in 0..3 {
            assert_eq!(c.read(8).status, Status::End);
        }
        assert_eq!(c.stats().underruns, 1);
    }

    #[test]
    fn an_old_generation_is_discarded() {
        let (mut p, mut c) = stereo(8);
        put(&mut p, &frames(0, 6));
        assert_eq!(values(c.read(2).block), frames(0, 2));
        p.finish();
        assert_eq!(p.new_generation(), 1);
        put(&mut p, &frames(50, 2));
        let got = c.read(8);
        assert_eq!((got.generation, got.status), (1, Status::Data));
        assert_eq!(values(got.block), frames(50, 2));
        // El fin de la generación vieja no vale para la nueva.
        assert_eq!(c.read(8).status, Status::Empty);
        assert_eq!(c.stats().discarded, 4);
        // Con el anillo lleno de audio viejo, leer cero cuadros hace lugar.
        put(&mut p, &frames(0, 8));
        p.new_generation();
        assert_eq!(put(&mut p, &frames(9, 1)), 0);
        c.read(0);
        assert_eq!(put(&mut p, &frames(9, 1)), 1);
    }

    #[test]
    fn counters_add_up() {
        let (mut p, mut c) = stereo(8);
        c.read(4);
        c.read(4);
        c.read(0);
        put(&mut p, &frames(0, 3));
        put(&mut p, &frames(3, 3));
        c.read(4);
        let expected = Stats {
            written: 6,
            read: 4,
            discarded: 0,
            underruns: 2,
            max_fill: 6,
        };
        assert_eq!(c.stats(), expected);
        assert_eq!(p.stats(), expected);
    }

    #[test]
    fn every_kind_comes_back_bit_for_bit() {
        fn check(kind: SampleKind, block: SourceBlock<'_>) {
            let (mut p, mut c) = ring(kind, 2, 4).unwrap();
            assert_eq!(p.write(&block), Ok(2));
            let got = c.read(4);
            assert_eq!(SampleKind::of(&got.block), kind);
            assert_eq!(values(got.block), values(block));
        }
        let s16 = [i16::MIN, i16::MAX, -1, 1];
        let s24 = [-8_388_608, 8_388_607, -1, 1];
        let s32 = [i32::MIN, i32::MAX, -1, 1];
        let f32s = [-1.0f32, 1.0e-40, f32::NAN, -0.0];
        check(SampleKind::S16, SourceBlock::S16(&s16));
        check(SampleKind::S24In32, SourceBlock::S24In32(&s24));
        check(SampleKind::S32, SourceBlock::S32(&s32));
        check(SampleKind::F32, SourceBlock::F32(&f32s));
    }

    #[test]
    fn wrong_blocks_and_sizes_are_refused() {
        assert!(matches!(
            ring(SampleKind::S16, 0, 8),
            Err(RingError::BadSize)
        ));
        assert!(matches!(
            ring(SampleKind::S16, 2, 0),
            Err(RingError::BadSize)
        ));
        let (mut p, _c) = stereo(8);
        assert_eq!(
            p.write(&SourceBlock::S16(&[0, 0])),
            Err(RingError::WrongKind)
        );
        assert_eq!(
            p.write(&SourceBlock::S32(&[0])),
            Err(RingError::PartialFrame)
        );
        assert_eq!(p.stats().written, 0);
    }

    #[test]
    fn two_threads_pass_a_sequence_without_loss_or_reorder() {
        const TOTAL: i32 = 200_000;
        let (mut p, mut c) = stereo(64);
        let writer = std::thread::spawn(move || {
            let mut next = 0;
            while next < TOTAL {
                let chunk = frames(next, (TOTAL - next).min(37));
                let wrote = put(&mut p, &chunk);
                next += wrote as i32;
                if wrote == 0 {
                    std::thread::yield_now();
                }
            }
            p.finish();
        });
        let mut next = 0;
        loop {
            let got = c.read(23);
            match got.status {
                Status::Data => {
                    let v = values(got.block);
                    let count = (v.len() / 2) as i32;
                    assert_eq!(v, frames(next, count));
                    next += count;
                }
                Status::Empty => std::thread::yield_now(),
                Status::End => break,
            }
        }
        writer.join().unwrap();
        assert_eq!(next, TOTAL);
    }

    #[test]
    fn two_threads_never_mix_generations() {
        const GENERATIONS: i32 = 200;
        const EACH: i32 = 300;
        let (mut p, mut c) = stereo(64);
        let writer = std::thread::spawn(move || {
            for g in 0..GENERATIONS {
                if g > 0 {
                    p.new_generation();
                }
                let mut done = 0;
                while done < EACH {
                    let chunk = frames(g * 1_000 + done, (EACH - done).min(29));
                    done += put(&mut p, &chunk) as i32;
                }
            }
            p.finish();
        });
        let (mut generation, mut next) = (0, 0);
        loop {
            let got = c.read(17);
            if i32::from(got.generation) != generation {
                assert!(i32::from(got.generation) > generation);
                generation = i32::from(got.generation);
                next = 0;
            }
            match got.status {
                Status::Data => {
                    let v = values(got.block);
                    // Cada cuadro es de la generación que declara la lectura.
                    for pair in v.chunks(2) {
                        assert_eq!(pair[0] / 1_000, generation);
                        assert!(pair[0] % 1_000 >= next);
                        next = pair[0] % 1_000 + 1;
                    }
                }
                Status::Empty => std::thread::yield_now(),
                Status::End => break,
            }
        }
        writer.join().unwrap();
        // La última llega hasta el final.
        assert_eq!((generation, next), (GENERATIONS - 1, EACH));
    }
}
