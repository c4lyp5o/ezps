//! The processor against the SingleStepTests R3000 vectors.
//!
//! `tests/data/r3000_sample.bin` is a sample of every opcode. Point
//! `EZPS_R3000_DIR` at the suite's `v1` folder to run all of them.

use ezps::cpu::{Bus, Cpu};
use std::collections::HashMap;

/// One access the vectors expect: value, kind, address, size.
struct Access {
    value: u32,
    kind: u32,
    address: u32,
    size: u32,
}

impl Access {
    /// The value where it is within its word.
    fn bits(&self) -> u32 {
        (self.value & (u64::MAX >> (64 - self.size * 8)) as u32) << ((self.address & 3) * 8)
    }
}

struct Memory {
    op: u32,
    accesses: Vec<Access>,
    wrong: Vec<String>,
}

const READ: u32 = 1;
const WRITE: u32 = 2;

impl Memory {
    fn read(&mut self, a: u32, size: u32) -> u32 {
        if let Some(x) = self.accesses.iter().find(|x| x.kind & READ != 0 && x.address == a && x.size == size) {
            return x.value;
        }
        // The unaligned loads and stores: the vectors have them in parts, and
        // the stores without a read.
        let part = |x: &&Access| x.address & !3 == a && size == 4;
        if !self.accesses.iter().any(|x| part(&x)) {
            self.wrong.push(format!("read of {size} at {a:08x}"));
        }
        let parts = self.accesses.iter().filter(part).filter(|x| x.kind & READ != 0);
        parts.fold(0, |v, x| v | x.bits())
    }

    fn write(&mut self, a: u32, v: u32, size: u32) {
        let mask = if size == 4 { u32::MAX } else { (1 << (size * 8)) - 1 };
        let expected = |x: &&Access| x.kind & WRITE != 0 && x.address == a && x.size == size && x.value & mask == v & mask;
        let part = |x: &Access| x.kind & WRITE != 0 && x.address & !3 == a && size == 4;
        let mut parts = self.accesses.iter().filter(|x| part(x)).peekable();
        let split = parts.peek().is_some()
            && parts.fold(0, |v, x| v | x.bits()) == v;
        if !split && !self.accesses.iter().any(|x| expected(&x)) {
            self.wrong.push(format!("write of {size} at {a:08x}: {v:08x}"));
        }
    }
}

impl Bus for Memory {
    fn fetch(&mut self, _pc: u32) -> Option<u32> {
        Some(self.op)
    }
    fn read8(&mut self, a: u32) -> u8 {
        self.read(a, 1) as u8
    }
    fn read16(&mut self, a: u32) -> u16 {
        self.read(a, 2) as u16
    }
    fn read32(&mut self, a: u32) -> u32 {
        self.read(a, 4)
    }
    fn write8(&mut self, a: u32, v: u32) {
        self.write(a, v, 1);
    }
    fn write16(&mut self, a: u32, v: u32) {
        self.write(a, v, 2);
    }
    fn write32(&mut self, a: u32, v: u32) {
        self.write(a, v, 4);
    }
}

struct Words<'a>(&'a [u8]);

impl Words<'_> {
    fn u32(&mut self) -> u32 {
        let (a, b) = self.0.split_at(4);
        self.0 = b;
        u32::from_le_bytes(a.try_into().unwrap())
    }
}

/// r0-31, hi, lo, epc, tar, cause, pc, branch target, slot, take, load target, load value.
type State = [u32; 43];

fn run(file: &[u8], name: &str, failed: &mut HashMap<String, (u32, String)>) -> u32 {
    let mut w = Words(file);
    let count = w.u32();
    for case in 0..count {
        w.0 = &w.0[51..];
        let op = w.u32();
        w.u32();
        let first: State = std::array::from_fn(|_| w.u32());
        let last: State = std::array::from_fn(|_| w.u32());
        let accesses = (0..w.u32())
            .map(|_| {
                let value = w.u32();
                w.u32();
                let kind = w.u32();
                let address = w.u32();
                w.u32();
                Access { value, kind, address, size: w.u32() }
            })
            .collect();
        let mut cpu = Cpu::new();
        cpu.sr = 0;
        cpu.r.copy_from_slice(&first[..32]);
        (cpu.hi, cpu.lo, cpu.epc, cpu.tar, cpu.cause, cpu.pc) =
            (first[32], first[33], first[34], first[35], first[36], first[37]);
        cpu.next = if first[39] != 0 && first[40] != 0 { first[38] } else { cpu.pc.wrapping_add(4) };
        cpu.slot = first[39] != 0;
        cpu.taken = first[40] != 0;
        if first[41] as i32 > 0 {
            (cpu.load_reg, cpu.load_value) = (first[41], first[42]);
        }
        let mut bus = Memory { op, accesses, wrong: Vec::new() };
        cpu.step(&mut bus);
        let mut wrong = bus.wrong;
        for i in 0..32 {
            if cpu.r[i] != last[i] {
                wrong.push(format!("r{i} {:08x}, not {:08x}", cpu.r[i], last[i]));
            }
        }
        for (what, got, want) in
            [("hi", cpu.hi, last[32]), ("lo", cpu.lo, last[33]), ("epc", cpu.epc, last[34]), ("pc", cpu.pc, last[37])]
        {
            if got != want {
                wrong.push(format!("{what} {got:08x}, not {want:08x}"));
            }
        }
        if last[39] != 0 && last[40] != 0 && cpu.next != last[38] {
            wrong.push(format!("goes to {:08x}, not {:08x}", cpu.next, last[38]));
        }
        if last[41] as i32 > 0 && (cpu.load_reg, cpu.load_value) != (last[41], last[42]) {
            wrong.push(format!("loads r{} {:08x}, not r{} {:08x}", cpu.load_reg, cpu.load_value, last[41], last[42]));
        }
        if !wrong.is_empty() {
            let e = failed.entry(name.to_string()).or_insert((0, format!("case {case}, {op:08x}: {}", wrong.join(", "))));
            e.0 += 1;
        }
    }
    count
}

#[test]
fn every_opcode_matches_the_vectors() {
    let mut failed = HashMap::new();
    let mut count = 0;
    if let Ok(dir) = std::env::var("EZPS_R3000_DIR") {
        for f in std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()) {
            count += run(&std::fs::read(&f).unwrap(), &f.file_name().unwrap().to_string_lossy(), &mut failed);
        }
    } else {
        // One block per opcode: its name, how long it is, and the block.
        let sample = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/r3000_sample.bin")).unwrap();
        let mut rest = &sample[..];
        while !rest.is_empty() {
            let name = String::from_utf8_lossy(&rest[..8]).trim_end().to_string();
            let len = u32::from_le_bytes(rest[8..12].try_into().unwrap()) as usize;
            count += run(&rest[12..12 + len], &name, &mut failed);
            rest = &rest[12 + len..];
        }
    }
    for (name, (n, first)) in &failed {
        println!("{name}: {n} failed. {first}");
    }
    println!("{count} cases");
    assert!(count > 1000);
    assert!(failed.is_empty(), "{} opcodes failed", failed.len());
}
