//! The console's kernel, written in Rust, for playing without a BIOS file.
//!
//! Games call it through tables in memory, patch it, and hang their own code
//! in its interrupt chains, so its shape in memory is the original's: the
//! tables, control blocks and entry points are where games look for them.
//! Behind each entry is a short piece of MIPS code with one reserved opcode
//! that lands in [`call`]. Everything the kernel remembers is in the
//! console's own memory, so save states hold it without any help.

mod card;
mod files;
#[cfg(test)]
mod tests;
mod text;

use crate::bus::{BIOS_SIZE, Bus, CLOCK, RAM_SIZE, irq};
use crate::cpu::{Bus as _, Cpu};
use crate::disc::Boot;

/// The reserved opcode; the number of the function is in its low bits.
const TRAP: u32 = 0xfc00_0000;

// The memory map.
const A_TABLE: u32 = 0x200;
const C_TABLE: u32 = 0x674;
const B_TABLE: u32 = 0x874;
const HANDLER: u32 = 0xc80;
/// Games patch code at fixed distances from here. It is never run.
const EARLY_CARD: u32 = 0xe00;
const STUBS: u32 = 0x1000;
/// After the stubs, which take 16 bytes for each number up to 21Dh.
const EXTRA: u32 = 0x3200;
/// `ChangeClearPAD`, and what games patch or call at distances from it.
const PAD_CODE: u32 = 0x4000;
const STACK_TOP: u32 = 0x8000_6ff0;
const VARS: u32 = 0x7000;
const DEVICES: u32 = 0x7800;
const FILES: u32 = 0x8648;
const BLOCKS: u32 = 0xe000;
const BLOCKS_END: u32 = 0x1_0000;

/// The kernel's variables, each a word.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Var {
    ChainLevel,
    ChainNext,
    ChainSecond,
    Hook,
    Leave,
    /// Callbacks that wait: how many, then their addresses.
    Queue,
    Heap = Var::Queue as u32 + 64,
    HeapEnd,
    BlocksAt,
    Random,
    StrtokAt,
    Errno,
    /// The numbers of threads and events, and the first stack.
    Threads,
    /// Whether each root counter acknowledges its own interrupt.
    CounterAck = Var::Threads as u32 + 3,
    IrqAck = Var::CounterAck as u32 + 4,
    PadBuffer = Var::IrqAck as u32 + 16,
    PadOutput = Var::PadBuffer as u32 + 2,
    PadOn = Var::PadOutput as u32 + 2,
    PadEnabled,
    PadAck,
    PadDest,
    CardEvent,
    CardStatus = Var::CardEvent as u32 + 2,
    WaitUntil = Var::CardStatus as u32 + 2,
    WaitUntilHigh,
    WaitResult,
    Waiting,
    FindSlot,
    FindNext,
    FindFlags,
    SortBase,
    SortCount,
    SortWidth,
    SortCall,
    SortAt,
    SortLow,
    SortHigh,
    CdSector,
    /// The chain elements of the four built-in handlers, four words each.
    Handlers,
    ExitHook = Var::Handlers as u32 + 16,
    /// Texts: the folder on the disc, and what is looked for on a card.
    Folder = Var::ExitHook as u32 + 12,
    Pattern = Var::Folder as u32 + 16,
    PadInner = Var::Pattern as u32 + 16,
    Temp = Var::PadInner as u32 + 20,
}

impl Var {
    fn at(self) -> u32 {
        VARS + self as u32 * 4
    }
}

/// Traps that are not in a table.
mod extra {
    pub const ENTER: u32 = 0x300;
    pub const CHAIN: u32 = 0x301;
    pub const FIRST_DONE: u32 = 0x302;
    pub const SECOND_DONE: u32 = 0x303;
    pub const CALLBACKS: u32 = 0x304;
    pub const HANDLER_END: u32 = 0x305;
    pub const HANDLE: u32 = 0x306;
    pub const EXEC_DONE: u32 = 0x30a;
    pub const SORT_NEXT: u32 = 0x30b;
    pub const SORT_ANSWER: u32 = 0x30c;
    pub const EXIT: u32 = 0x30d;
    pub const PAD_OUTPUT: u32 = 0x30e;
    pub const PAD_ENABLE: u32 = 0x30f;
    pub const PAD_DISABLE: u32 = 0x310;
}

// Opcodes.
const NOP: u32 = 0;
const JR_RA: u32 = 0x03e0_0008;
const fn lui(reg: u32, v: u32) -> u32 {
    0x3c00_0000 | reg << 16 | v & 0xffff
}
const fn addiu(to: u32, from: u32, v: i32) -> u32 {
    0x2400_0000 | from << 21 | to << 16 | v as u32 & 0xffff
}
const fn lw(to: u32, from: u32, v: i32) -> u32 {
    0x8c00_0000 | from << 21 | to << 16 | v as u32 & 0xffff
}
const fn sw(what: u32, to: u32, v: i32) -> u32 {
    0xac00_0000 | to << 21 | what << 16 | v as u32 & 0xffff
}
const fn jr(reg: u32) -> u32 {
    reg << 21 | 8
}

// Registers.
const V0: usize = 2;
const A0: usize = 4;
const S0: usize = 16;
const GP: usize = 28;
const SP: usize = 29;
const FP: usize = 30;
const RA: usize = 31;

const VERSION: &[u8] = b"CEX-3000/1001/1002 by ezps\0";

/// What stands in for the BIOS chip: its date and names, no code.
pub fn rom() -> Box<[u8]> {
    let mut rom = vec![0; BIOS_SIZE];
    rom[0x100..0x108].copy_from_slice(&[0x04, 0x12, 0x95, 0x19, 3, 0, 0, 0]);
    rom[0x108..0x108 + VERSION.len()].copy_from_slice(VERSION);
    rom[0x7ff32..0x7ff54].copy_from_slice(b"System ROM Version 4.5 05/25/00 A\0");
    rom.into_boxed_slice()
}

impl Bus {
    fn var(&self, v: Var) -> u32 {
        self.peek(v.at())
    }

    fn set_var(&mut self, v: Var, value: u32) {
        self.poke(v.at(), value);
    }

    /// Element `i` of a variable that is a list.
    fn item(&self, v: Var, i: u32) -> u32 {
        self.peek(v.at() + i * 4)
    }

    fn set_item(&mut self, v: Var, i: u32, value: u32) {
        self.poke(v.at() + i * 4, value);
    }

    /// The text at `a`, up to its zero.
    fn text(&self, a: u32) -> Vec<u8> {
        (0..4096).map(|i| self.peek8(a.wrapping_add(i))).take_while(|&c| c != 0).collect()
    }

    fn put_code(&mut self, at: u32, code: &[u32]) {
        for (i, op) in code.iter().enumerate() {
            self.poke(at + i as u32 * 4, *op);
        }
    }

    fn thread(&self) -> u32 {
        self.peek(self.peek(0x108))
    }

    fn acknowledge(&mut self, n: u32) {
        self.irq_stat &= !(1 << n);
        self.set_line();
    }
}

/// Put the kernel into memory.
fn install(bus: &mut Bus, threads: u32, events: u32, stack: u32) {
    bus.put_code(0, &[3, 0x275a_0c80, 0x0340_0008, 0]);
    bus.poke(0x60, 2);
    bus.poke(0x68, 0xff);
    bus.put_code(0x80, &[lui(26, 0), addiu(26, 26, HANDLER as i32), jr(26), NOP]);
    // The three ways in: the function's number is in t1.
    for (vector, code, table) in [(0xa0, 0xa00, A_TABLE), (0xb0, 0xa40, B_TABLE), (0xc0, 0xa80, C_TABLE)] {
        bus.put_code(vector, &[lui(8, 0), addiu(8, 8, code as i32), jr(8), NOP]);
        // sll t2, t1, 2
        bus.put_code(code, &[9 << 16 | 10 << 11 | 2 << 6, lw(10, 10, table as i32), NOP, jr(10), NOP]);
    }
    for (first, count, table) in [(0, 0xc0, A_TABLE), (0x100, 0x5e, B_TABLE), (0x200, 0x1e, C_TABLE)] {
        for n in 0..count {
            let at = STUBS + (first + n) * 16;
            bus.put_code(at, &[TRAP | (first + n), JR_RA, NOP, NOP]);
            bus.poke(table + n * 4, at);
        }
    }

    // The exception handler. The words at 28h, 70h and 80h are where games
    // put theirs: they run, and find k0 and the registers as they expect.
    let (hi, lo) = (0, EARLY_CARD);
    bus.put_code(HANDLER, &[TRAP | extra::ENTER]);
    bus.put_code(
        HANDLER + 0x28,
        &[sw(1, 26, 4), sw(2, 26, 8), sw(3, 26, 12), sw(31, 26, 0x7c), 0x4003_7000, NOP],
    );
    bus.put_code(HANDLER + 0x70, &[lui(2, hi), addiu(2, 2, lo as i32), NOP, NOP]);
    bus.put_code(HANDLER + 0x90, &[TRAP | extra::CHAIN, NOP]);
    bus.poke(C_TABLE + 6 * 4, HANDLER);

    // Pieces that return into the kernel.
    for n in [extra::FIRST_DONE, extra::SECOND_DONE, extra::EXEC_DONE, extra::EXIT] {
        bus.put_code(ret(n), &[TRAP | n, JR_RA, NOP]);
    }
    // What may run callbacks has room on the stack to return over.
    let framed = |first: u32, last: u32| {
        [
            addiu(29, 29, -24),
            sw(31, 29, 16),
            TRAP | first,
            TRAP | extra::CALLBACKS,
            lw(31, 29, 16),
            NOP,
            last,
            JR_RA,
            addiu(29, 29, 24),
        ]
    };
    for n in 0..4 {
        bus.put_code(framed_at(n), &framed(extra::HANDLE + n, TRAP | extra::HANDLER_END));
        let element = Var::Handlers.at() + n * 16;
        bus.put_code(element, &[0, 0, framed_at(n), 0]);
    }
    bus.put_code(framed_at(4), &framed(0x107, NOP));
    bus.poke(B_TABLE + 7 * 4, framed_at(4));
    let sort = framed_at(5);
    bus.put_code(sort, &framed(0x31, NOP));
    bus.put_code(sort + 12, &[TRAP | extra::SORT_NEXT]);
    bus.put_code(ret(extra::SORT_ANSWER), &[TRAP | extra::SORT_ANSWER, NOP]);
    bus.poke(A_TABLE + 0x31 * 4, sort);
    // Some games read where the configuration is out of GetConf's code.
    let conf = framed_at(6);
    bus.put_code(conf, &[lui(8, 0), lw(9, 8, Var::Threads.at() as i32 + 8), TRAP | 0x9d, JR_RA, NOP]);
    bus.poke(A_TABLE + 0x9d * 4, conf);

    let trap = |n| [TRAP | n, JR_RA, NOP];
    bus.put_code(PAD_CODE, &trap(0x15b));
    bus.put_code(PAD_CODE + 0x7a0, &trap(extra::PAD_OUTPUT));
    bus.put_code(PAD_CODE + 0x884, &trap(extra::PAD_ENABLE));
    bus.put_code(PAD_CODE + 0x894, &trap(extra::PAD_DISABLE));
    bus.poke(B_TABLE + 0x5b * 4, PAD_CODE);

    bus.put_code(Var::ExitHook.at(), &[STUBS + 0x117 * 16, STACK_TOP - 4]);
    bus.set_var(Var::Hook, Var::ExitHook.at());
    files::install(bus);
    set_conf(bus, threads, events, stack);
}

/// Where the code that comes back with trap `n` is.
fn ret(n: u32) -> u32 {
    EXTRA + (n - 0x300) * 16
}

fn framed_at(n: u32) -> u32 {
    EXTRA + 0x200 + n * 0x40
}

/// Lay out the control blocks: chains, process, threads and events.
fn set_conf(bus: &mut Bus, threads: u32, events: u32, stack: u32) {
    let (threads, events) = (threads.clamp(1, 16), events.clamp(1, 128));
    bus.set_item(Var::Threads, 0, threads);
    bus.set_item(Var::Threads, 1, events);
    bus.set_item(Var::Threads, 2, stack);
    let used = if bus.peek(0x108) != 0 { bus.peek(bus.thread()) } else { 0 };
    for a in (BLOCKS..BLOCKS_END).step_by(4) {
        if used == 0 || !(0x24..0x24 + 0xc0).contains(&(a - BLOCKS)) {
            bus.poke(a, 0);
        }
    }
    let (chains, process, tcb) = (BLOCKS, BLOCKS + 0x20, BLOCKS + 0x24);
    let evcb = tcb + threads * 0xc0;
    let kseg = 0x8000_0000;
    for (at, v) in [
        (0x100, kseg + chains), (0x104, 0x20), (0x108, kseg + process), (0x10c, 4), (0x110, kseg + tcb),
        (0x114, threads * 0xc0), (0x120, kseg + evcb), (0x124, events * 0x1c), (0x140, kseg + FILES), (0x144, 16 * 0x2c),
        (0x150, kseg + DEVICES), (0x154, 10 * 0x50),
    ] {
        bus.poke(at, v);
    }
    bus.set_var(Var::BlocksAt, evcb + events * 0x1c);
    bus.poke(process, kseg + tcb);
    bus.poke(tcb, 0x4000);
    for n in 1..threads {
        bus.poke(tcb + n * 0xc0, 0x1000);
    }
    for n in 0..4 {
        bus.set_item(Var::CounterAck, n, 1);
    }
    for (level, handler) in [(0, 0), (1, 1), (3, 3)] {
        enqueue(bus, level, Var::Handlers.at() + handler * 16);
    }
    if bus.var(Var::PadOn) != 0 {
        start_pads(bus);
    }
}

/// Start a program that was read from a disc, or given alone.
pub fn boot(bus: &mut Bus, cpu: &mut Cpu, exe: &[u8], boot: Option<&Boot>) -> Result<(), String> {
    if exe.get(..8) != Some(b"PS-X EXE") {
        return Err("this is not a PlayStation program".into());
    }
    let (threads, events, stack) = boot.map_or((4, 16, 0x801f_ff00), |b| (b.threads, b.events, b.stack));
    install(bus, threads, events, stack);
    if let Some(b) = boot {
        let text = format!("cdrom:{}\0", b.path);
        bus.poke_bytes(0x180, &text.as_bytes()[..text.len().min(0x80)]);
        if !b.argument.is_empty() {
            let text = format!("{}\0", b.argument);
            bus.poke_bytes(0x180, &text.as_bytes()[..text.len().min(0x80)]);
        }
    }
    let head = Var::Temp.at();
    bus.poke_bytes(head, &exe[0x10..0x4c]);
    load_body(bus, exe, head);
    let (base, offset) = (bus.peek(head + 0x20), bus.peek(head + 0x24));
    let stack = if base != 0 { base.wrapping_add(offset) } else { stack };
    // The console's own start leaves sound and picture on.
    bus.spu.write(0x180, 0x3fff);
    bus.spu.write(0x182, 0x3fff);
    bus.spu.write(0x1aa, 0xc000);
    bus.gpu.control(0x0300_0000);
    bus.gpu.control(0x0800_0001);
    // And the drive's interrupts: the games' library counts on it.
    bus.cd.mask = 0x1f;

    *cpu = Cpu::new();
    cpu.sr = 0x4000_0401;
    cpu.r[GP] = bus.peek(head + 4);
    cpu.r[SP] = stack;
    cpu.r[FP] = stack;
    cpu.r[A0] = 1;
    cpu.r[RA] = ret(extra::EXIT);
    cpu.jump(bus.peek(head));
    Ok(())
}

/// Copy a program into memory. `head` is where its header is.
fn load_body(bus: &mut Bus, exe: &[u8], head: u32) {
    let (to, size) = (bus.peek(head + 8), bus.peek(head + 12) as usize);
    let body = &exe[exe.len().min(0x800)..];
    bus.poke_bytes(to, &body[..body.len().min(size).min(RAM_SIZE)]);
    let (at, n) = (bus.peek(head + 0x18), bus.peek(head + 0x1c));
    for i in 0..n.min(RAM_SIZE as u32) {
        bus.poke8(at + i, 0);
    }
    bus.flush_cache();
}

// ---- interrupts --------------------------------------------------------------

fn enqueue(bus: &mut Bus, level: u32, element: u32) {
    let head = bus.peek(0x100) + (level & 3) * 8;
    bus.poke(element, bus.peek(head));
    bus.poke(head, element);
}

fn dequeue(bus: &mut Bus, level: u32, element: u32) -> bool {
    let mut at = bus.peek(0x100) + (level & 3) * 8;
    for _ in 0..64 {
        let next = bus.peek(at);
        if next == 0 {
            break;
        }
        if next & 0x1f_ffff == element & 0x1f_ffff {
            bus.poke(at, bus.peek(next));
            return true;
        }
        at = next;
    }
    false
}

fn save_thread(bus: &mut Bus, cpu: &Cpu, pc: u32, sr: u32) {
    let regs = bus.thread() + 8;
    for (i, v) in cpu.r.iter().enumerate() {
        if i != 26 {
            bus.poke(regs + i as u32 * 4, *v);
        }
    }
    for (i, v) in [pc, cpu.hi, cpu.lo, sr, cpu.cause].into_iter().enumerate() {
        bus.poke(regs + 0x80 + i as u32 * 4, v);
    }
}

/// Go on where the current thread was.
fn return_from_exception(bus: &mut Bus, cpu: &mut Cpu) {
    let regs = bus.thread() + 8;
    for (i, r) in cpu.r.iter_mut().enumerate().skip(1) {
        *r = bus.peek(regs + i as u32 * 4);
    }
    let pc = bus.peek(regs + 0x80);
    cpu.r[26] = pc;
    cpu.hi = bus.peek(regs + 0x84);
    cpu.lo = bus.peek(regs + 0x88);
    cpu.sr = bus.peek(regs + 0x8c);
    cpu.leave_exception();
    cpu.jump(pc);
    bus.now += 80;
}

fn enter(bus: &mut Bus, cpu: &mut Cpu) {
    save_thread(bus, cpu, cpu.epc, cpu.sr);
    let regs = bus.thread() + 8;
    cpu.r[26] = regs;
    cpu.r[SP] = STACK_TOP;
    cpu.r[FP] = STACK_TOP;
    bus.set_var(Var::Leave, 0);
    bus.set_var(Var::Queue, 0);
    bus.now += 100;
}

/// Call the next handler in the chains, or leave when there is none.
fn walk(bus: &mut Bus, cpu: &mut Cpu) {
    loop {
        let element = bus.var(Var::ChainNext);
        if element == 0 {
            let level = bus.var(Var::ChainLevel) + 1;
            if level == 4 {
                break;
            }
            bus.set_var(Var::ChainLevel, level);
            bus.set_var(Var::ChainNext, bus.peek(bus.peek(0x100) + level * 8));
            continue;
        }
        bus.set_var(Var::ChainNext, bus.peek(element));
        bus.set_var(Var::ChainSecond, bus.peek(element + 4));
        let first = bus.peek(element + 8);
        bus.now += 20;
        if first != 0 {
            cpu.r[RA] = ret(extra::FIRST_DONE);
            return cpu.jump(first);
        }
    }
    let hook = bus.var(Var::Hook);
    if hook == Var::ExitHook.at() {
        return return_from_exception(bus, cpu);
    }
    long_jump(bus, cpu, hook, 1);
}

fn long_jump(bus: &Bus, cpu: &mut Cpu, buffer: u32, value: u32) {
    let at = |i: u32| bus.peek(buffer + i * 4);
    cpu.r[SP] = at(1);
    cpu.r[FP] = at(2);
    for i in 0..8 {
        cpu.r[S0 + i] = at(3 + i as u32);
    }
    cpu.r[GP] = at(11);
    cpu.r[V0] = value;
    cpu.r[RA] = at(0);
    cpu.jump(at(0));
}

/// What happened, if not an interrupt.
fn handle_exception(bus: &mut Bus) {
    let t = bus.thread();
    let code = bus.peek(t + 0x98) >> 2 & 31;
    let (epc, sr) = (bus.peek(t + 0x88), bus.peek(t + 0x94));
    let result = t + 8 + 2 * 4;
    match code {
        0 => return,
        8 => {
            bus.poke(t + 0x88, epc.wrapping_add(4));
            match bus.peek(t + 8 + 4 * 4) {
                0 => {}
                1 => {
                    bus.poke(result, (sr & 0x404 == 0x404) as u32);
                    bus.poke(t + 0x94, sr & !0x404);
                }
                2 => bus.poke(t + 0x94, sr | 0x404),
                3 => {
                    bus.poke(result, 1);
                    bus.poke(bus.peek(0x108), bus.peek(t + 8 + 5 * 4));
                }
                _ => deliver(bus, 0xf000_0010, 0x4000),
            }
        }
        _ => {
            deliver(bus, 0xf000_0010, 0x1000);
            // Programs put their own function here to see their mistakes.
            let hooked = bus.peek(A_TABLE + 0x40 * 4) != STUBS + 0x40 * 16;
            if code == 9 && !hooked {
                // A check that nobody looks at, like a division by zero.
                bus.poke(t + 0x88, epc.wrapping_add(4));
            } else {
                if !hooked {
                    let ra = bus.peek(t + 8 + 31 * 4);
                    bus.print_line(&format!("ezps: exception {code} at {epc:08x}, called from {ra:08x}"));
                }
                return bus.set_var(Var::Leave, 2);
            }
        }
    }
    bus.set_var(Var::Leave, 1);
}

fn handle_counters(bus: &mut Bus) {
    let waiting = bus.irq_stat & bus.irq_mask;
    for (n, line) in [(2, 6), (1, 5), (0, 4), (3, irq::VBLANK)] {
        if waiting >> line & 1 != 0 {
            deliver(bus, 0xf200_0000 + n, 2);
            if bus.item(Var::CounterAck, n) != 0 {
                bus.acknowledge(line);
                bus.set_var(Var::Leave, 1);
                return;
            }
        }
    }
}

fn handle_pads(bus: &mut Bus) {
    if bus.irq_stat & bus.irq_mask & 1 == 0 {
        return;
    }
    if bus.var(Var::PadEnabled) != 0 {
        for slot in 0..2 {
            read_pad(bus, slot);
        }
        let dest = bus.var(Var::PadDest);
        if dest != 0 {
            let v = pad_dr(bus);
            bus.poke(dest, v);
        }
    }
    if bus.var(Var::PadAck) != 0 {
        bus.acknowledge(irq::VBLANK);
    }
    card::deliver_waiting(bus);
}

fn handle_default(bus: &mut Bus) {
    const CLASS: [u32; 11] = [1, 2, 3, 4, 5, 6, 6, 8, 11, 9, 10];
    let waiting = bus.irq_stat & bus.irq_mask;
    for n in 0..11 {
        if waiting >> n & 1 != 0 {
            deliver(bus, 0xf000_0000 | CLASS[n as usize], 0x1000);
            if bus.item(Var::IrqAck, n) != 0 {
                bus.acknowledge(n);
            }
        }
    }
}

// ---- events ------------------------------------------------------------------

/// The control block of an event.
fn event(bus: &Bus, handle: u32) -> Option<u32> {
    let n = handle & 0xffff;
    (n * 0x1c < bus.peek(0x124)).then(|| bus.peek(0x120) + n * 0x1c)
}

fn events(bus: &Bus) -> impl Iterator<Item = u32> + use<> {
    let base = bus.peek(0x120);
    (0..bus.peek(0x124) / 0x1c).map(move |n| base + n * 0x1c)
}

const FREE: u32 = 0;
const DISABLED: u32 = 0x1000;
const BUSY: u32 = 0x2000;
const READY: u32 = 0x4000;

fn deliver(bus: &mut Bus, class: u32, spec: u32) {
    for e in events(bus) {
        if bus.peek(e) != class || bus.peek(e + 4) != BUSY || bus.peek(e + 8) != spec {
            continue;
        }
        let func = bus.peek(e + 16);
        if bus.peek(e + 12) == 0x2000 {
            bus.poke(e + 4, READY);
        } else if func != 0 {
            let n = bus.var(Var::Queue);
            if n < 63 {
                bus.set_item(Var::Queue, 1 + n, func);
                bus.set_var(Var::Queue, n + 1);
            }
        }
    }
}

fn undeliver(bus: &mut Bus, class: u32, spec: u32) {
    for e in events(bus) {
        if bus.peek(e) == class && bus.peek(e + 4) == READY && bus.peek(e + 8) == spec && bus.peek(e + 12) == 0x2000 {
            bus.poke(e + 4, BUSY);
        }
    }
}

/// Run the callbacks that wait, one after another, and come back here.
fn run_callbacks(bus: &mut Bus, cpu: &mut Cpu, here: u32) {
    let n = bus.var(Var::Queue);
    if n == 0 {
        return;
    }
    let func = bus.item(Var::Queue, 1);
    for i in 1..n {
        bus.set_item(Var::Queue, i, bus.item(Var::Queue, i + 1));
    }
    bus.set_var(Var::Queue, n - 1);
    cpu.r[RA] = here;
    cpu.jump(func);
}

// ---- pads --------------------------------------------------------------------

fn start_pads(bus: &mut Bus) {
    let element = Var::Handlers.at() + 2 * 16;
    dequeue(bus, 2, element);
    enqueue(bus, 2, element);
    bus.set_var(Var::PadOn, 1);
    bus.set_var(Var::PadAck, 1);
    bus.set_item(Var::CounterAck, 3, 0);
    bus.irq_mask |= 1;
    bus.set_line();
}

fn stop_pads(bus: &mut Bus) {
    dequeue(bus, 2, Var::Handlers.at() + 2 * 16);
    bus.set_var(Var::PadOn, 0);
    bus.set_item(Var::CounterAck, 3, 1);
}

fn init_pads(bus: &mut Bus, buffers: [u32; 2], sizes: [u32; 2]) {
    for slot in 0..2 {
        bus.set_item(Var::PadBuffer, slot, buffers[slot as usize]);
        for i in 0..sizes[slot as usize].min(0x22) {
            bus.poke8(buffers[slot as usize] + i, 0);
        }
    }
    bus.set_var(Var::PadEnabled, 1);
}

fn read_pad(bus: &mut Bus, slot: u32) {
    let buffer = bus.item(Var::PadBuffer, slot);
    if buffer == 0 {
        return;
    }
    let output = bus.item(Var::PadOutput, slot);
    let motors: [u8; 2] = if output != 0 && bus.peek8(output) != 0 {
        // The original swaps each pair.
        [bus.peek8(output + 1), bus.peek8(output)]
    } else {
        [0; 2]
    };
    match bus.sio.pads[slot as usize].poll(motors) {
        Some(answer) => {
            bus.poke8(buffer, 0);
            bus.poke_bytes(buffer + 1, &answer);
        }
        None => bus.poke8(buffer, 0xff),
    }
}

/// Both pads' buttons in a word, for the oldest programs.
fn pad_dr(bus: &Bus) -> u32 {
    (0..2).fold(0, |v, slot| {
        let b = bus.item(Var::PadBuffer, slot);
        let ok = b != 0 && bus.peek8(b) == 0 && bus.peek8(b + 1) == 0x41;
        let buttons = if ok { (bus.peek8(b + 2) as u32) << 8 | bus.peek8(b + 3) as u32 } else { 0xffff };
        v | buttons << (slot * 16)
    })
}

// ---- memory ------------------------------------------------------------------

fn malloc(bus: &mut Bus, size: u32) -> u32 {
    let size = size.wrapping_add(3) & !3;
    let end = bus.var(Var::HeapEnd);
    let mut at = bus.var(Var::Heap);
    while at != 0 && at + 4 <= end {
        let head = bus.peek(at);
        if head & 1 != 0 {
            // Join the free blocks after it.
            let mut free = head & !1;
            while at + 4 + free < end && bus.peek(at + 4 + free) & 1 != 0 {
                free += 4 + (bus.peek(at + 4 + free) & !1);
            }
            bus.poke(at, free | 1);
            if free >= size {
                if free > size + 4 {
                    bus.poke(at + 4 + size, (free - size - 4) | 1);
                    bus.poke(at, size);
                } else {
                    bus.poke(at, free);
                }
                return at + 4;
            }
        }
        at += 4 + (bus.peek(at) & !1);
    }
    0
}

// ---- sorting, with the program's own comparison ------------------------------

/// Ask for the next comparison of a sort by insertion, looked up by halves.
fn sort_next(bus: &mut Bus, cpu: &mut Cpu) {
    let (base, count, width) = (bus.var(Var::SortBase), bus.var(Var::SortCount), bus.var(Var::SortWidth));
    loop {
        let (at, low, high) = (bus.var(Var::SortAt), bus.var(Var::SortLow), bus.var(Var::SortHigh));
        if at >= count {
            return;
        }
        if low < high {
            cpu.r[A0] = base + at * width;
            cpu.r[A0 + 1] = base + (low + high) / 2 * width;
            cpu.r[RA] = ret(extra::SORT_ANSWER);
            return cpu.jump(bus.var(Var::SortCall));
        }
        let from: Vec<u8> = (0..(at - low) * width).map(|i| bus.peek8(base + low * width + i)).collect();
        let moved: Vec<u8> = (0..width).map(|i| bus.peek8(base + at * width + i)).collect();
        bus.poke_bytes(base + low * width, &moved);
        bus.poke_bytes(base + (low + 1) * width, &from);
        bus.set_var(Var::SortAt, at + 1);
        bus.set_var(Var::SortLow, 0);
        bus.set_var(Var::SortHigh, at + 1);
    }
}

// ---- the calls ---------------------------------------------------------------

impl Bus {
    fn print_line(&mut self, text: &str) {
        for c in text.bytes().chain(*b"\n") {
            self.print(c);
        }
    }

    /// Answer the call in progress with `value`, but only after `cycles`.
    /// Interrupts go on meanwhile.
    fn answer_later(&mut self, cpu: &mut Cpu, value: u32, cycles: u64) {
        let until = self.now + cycles;
        self.set_var(Var::WaitUntil, until as u32);
        self.set_var(Var::WaitUntilHigh, (until >> 32) as u32);
        self.set_var(Var::WaitResult, value);
        self.set_var(Var::Waiting, cpu.pc);
        self.idle(cpu);
    }

    /// Run the present trap again when something has happened.
    fn idle(&mut self, cpu: &mut Cpu) {
        self.now = self.now.max(self.next);
        cpu.jump(cpu.pc.wrapping_sub(4));
    }
}

/// The trap `op`. False when it is none of ours.
pub fn call(bus: &mut Bus, cpu: &mut Cpu, op: u32) -> bool {
    if cpu.pc & 0x1fff_ffff >= 0x1_0000 || op & 0x03ff_fc00 != 0 {
        return false;
    }
    cpu.finish_load();
    let n = op & 0x3ff;
    // Is this the end of a call that takes its time?
    if bus.var(Var::Waiting) == cpu.pc && n < 0x300 {
        let until = bus.var(Var::WaitUntil) as u64 | (bus.var(Var::WaitUntilHigh) as u64) << 32;
        if bus.now < until {
            bus.now = bus.next.min(until).max(bus.now);
            cpu.jump(cpu.pc.wrapping_sub(4));
        } else {
            bus.set_var(Var::Waiting, 0);
            cpu.r[V0] = bus.var(Var::WaitResult);
        }
        return true;
    }
    match n {
        extra::ENTER => enter(bus, cpu),
        extra::CHAIN => {
            bus.set_var(Var::ChainLevel, 0);
            bus.set_var(Var::ChainNext, bus.peek(bus.peek(0x100)));
            walk(bus, cpu);
        }
        extra::FIRST_DONE => {
            let second = bus.var(Var::ChainSecond);
            if cpu.r[V0] != 0 && second != 0 {
                cpu.r[A0] = cpu.r[V0];
                cpu.r[RA] = ret(extra::SECOND_DONE);
                cpu.jump(second);
            } else {
                walk(bus, cpu);
            }
        }
        extra::SECOND_DONE => walk(bus, cpu),
        extra::CALLBACKS => run_callbacks(bus, cpu, cpu.pc.wrapping_sub(4)),
        extra::HANDLER_END => {
            cpu.r[V0] = 0;
            match bus.var(Var::Leave) {
                0 => {}
                1 => return_from_exception(bus, cpu),
                _ => {
                    cpu.r[RA] = STUBS + 0x117 * 16;
                    cpu.jump(bus.peek(A_TABLE + 0x40 * 4));
                }
            }
        }
        extra::HANDLE => handle_exception(bus),
        0x307 => handle_counters(bus),
        0x308 => handle_pads(bus),
        0x309 => handle_default(bus),
        extra::EXEC_DONE => {
            let head = cpu.r[S0];
            for (i, reg) in [SP, FP, GP, RA, S0].into_iter().enumerate() {
                cpu.r[reg] = bus.peek(head + 0x28 + i as u32 * 4);
            }
            cpu.r[V0] = 1;
        }
        extra::SORT_NEXT => sort_next(bus, cpu),
        extra::SORT_ANSWER => {
            let middle = (bus.var(Var::SortLow) + bus.var(Var::SortHigh)) / 2;
            if (cpu.r[V0] as i32) < 0 {
                bus.set_var(Var::SortHigh, middle);
            } else {
                bus.set_var(Var::SortLow, middle + 1);
            }
            cpu.jump(framed_at(5) + 12);
        }
        extra::EXIT => bus.idle(cpu),
        extra::PAD_OUTPUT => {
            bus.set_item(Var::PadOutput, 0, cpu.r[A0]);
            bus.set_item(Var::PadOutput, 1, cpu.r[A0 + 2]);
        }
        extra::PAD_ENABLE => bus.set_var(Var::PadEnabled, 1),
        extra::PAD_DISABLE => bus.set_var(Var::PadEnabled, 0),
        // The same functions are in two tables.
        0x132..0x13c => function(bus, cpu, n - 0x132),
        0x13c..0x140 => function(bus, cpu, n - 0x13c + 0x3b),
        _ => function(bus, cpu, n),
    }
    true
}

/// Function `n`: A(n), B(n - 100h) or C(n - 200h).
fn function(bus: &mut Bus, cpu: &mut Cpu, n: u32) {
    let [a, b, c, d] = [0, 1, 2, 3].map(|i| cpu.r[A0 + i]);
    let sp = cpu.r[SP];
    bus.now += 30;
    let none = cpu.r[V0];
    let result = match n {
        0x00..=0x09 | 0x41 | 0x42 | 0x51 | 0x5f..=0x6e | 0x78..=0x81 | 0xa4..=0xa6 | 0x140..=0x146 | 0x154 | 0x155
        | 0x159 => return files::call(bus, cpu, n),
        0x0a..=0x2e | 0x3b..=0x3f => text::call(bus, cpu, n),
        0xab | 0xac | 0xad | 0xaf | 0x14a..=0x150 | 0x158 | 0x15c | 0x15d => return card::call(bus, cpu, n),
        0x2f => {
            let v = bus.var(Var::Random).wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039);
            bus.set_var(Var::Random, v);
            v >> 16 & 0x7fff
        }
        0x30 => {
            bus.set_var(Var::Random, a);
            none
        }
        0x31 => {
            for (var, v) in [
                (Var::SortBase, a),
                (Var::SortCount, b),
                (Var::SortWidth, c),
                (Var::SortCall, d),
                (Var::SortAt, 1),
                (Var::SortLow, 0),
                (Var::SortHigh, 1),
            ] {
                bus.set_var(var, v);
            }
            none
        }
        0x33 => malloc(bus, a),
        0x34 => {
            if a != 0 {
                bus.poke(a - 4, bus.peek(a - 4) | 1);
            }
            none
        }
        0x37 => {
            let size = a.wrapping_mul(b);
            let at = malloc(bus, size);
            for i in 0..if at != 0 { size } else { 0 } {
                bus.poke8(at + i, 0);
            }
            at
        }
        0x38 => {
            if a == 0 {
                malloc(bus, b)
            } else {
                let to = if b != 0 { malloc(bus, b) } else { 0 };
                if to != 0 {
                    let old = bus.peek(a - 4) & !1;
                    for i in 0..old.min(b) {
                        bus.poke8(to + i, bus.peek8(a + i));
                    }
                }
                if to != 0 || b == 0 {
                    bus.poke(a - 4, bus.peek(a - 4) | 1);
                }
                to
            }
        }
        0x39 => {
            let size = b & !3;
            let at = (a + 3) & !3;
            bus.set_var(Var::Heap, at);
            bus.set_var(Var::HeapEnd, at.wrapping_add(size));
            bus.poke(at, size.saturating_sub(4) | 1);
            none
        }
        0x3a => {
            bus.print_line("ezps: the program ended");
            return cpu.jump(ret(extra::EXIT));
        }
        0x40 | 0xa1 => {
            bus.print_line(&format!("ezps: the program gave up ({a:x}, {b:x})"));
            return cpu.jump(ret(extra::EXIT));
        }
        0x43 => {
            for (i, reg) in [SP, FP, GP, RA, S0].into_iter().enumerate() {
                bus.poke(a + 0x28 + i as u32 * 4, cpu.r[reg]);
            }
            let (base, offset) = (bus.peek(a + 0x20), bus.peek(a + 0x24));
            if base != 0 {
                cpu.r[SP] = base.wrapping_add(offset);
                cpu.r[FP] = cpu.r[SP];
            }
            let (fill, size) = (bus.peek(a + 0x18), bus.peek(a + 0x1c));
            for i in 0..size.min(RAM_SIZE as u32) {
                bus.poke8(fill + i, 0);
            }
            cpu.r[GP] = bus.peek(a + 4);
            cpu.r[S0] = a;
            cpu.r[A0] = b;
            cpu.r[A0 + 1] = c;
            cpu.r[RA] = ret(extra::EXEC_DONE);
            return cpu.jump(bus.peek(a));
        }
        0x44 => {
            bus.flush_cache();
            bus.now += 2000;
            none
        }
        0x46 | 0x47 => {
            let words = d_size(c, d);
            let from = bus.peek(sp + 16);
            for v in [0xa000_0000, a & 0xffff | b << 16, c & 0xffff | d << 16] {
                bus.write32(GP0, v);
            }
            for i in 0..words {
                bus.write32(GP0, bus.peek(from + i * 4));
            }
            bus.now += words as u64 * 4;
            from + words * 4
        }
        0x48 => {
            bus.write32(GP1, a);
            none
        }
        0x49 => {
            bus.write32(GP0, a);
            0
        }
        0x4a => {
            for i in 0..b {
                bus.write32(GP0, bus.peek(a + i * 4));
            }
            0
        }
        0x4b => {
            bus.write32(GP1, 0x0400_0002);
            let enable = bus.read32(0x1f80_10f0);
            bus.write32(0x1f80_10f0, enable | 0x800);
            bus.write32(0x1f80_10a0, a);
            bus.write32(0x1f80_10a4, 0);
            bus.write32(0x1f80_10a8, 0x0100_0401);
            none
        }
        0x4c => {
            bus.write32(0x1f80_10a8, 0x401);
            for v in [0x0400_0000, 0x0200_0000, 0x0100_0000] {
                bus.write32(GP1, v);
            }
            GP1
        }
        0x4d => bus.read32(GP1),
        0x4e => {
            // Until the list has gone and the drawing is done.
            let busy = bus.read32(0x1f80_10a8) >> 24 & 1 != 0 || bus.read32(GP1) >> 26 & 1 == 0;
            if busy {
                return bus.idle(cpu);
            }
            0
        }
        0x9c => {
            set_conf(bus, b, a, c);
            none
        }
        0x9d => {
            for (to, i) in [(a, 1), (b, 0), (c, 2)] {
                bus.poke(to, bus.item(Var::Threads, i));
            }
            none
        }
        0x9f => {
            bus.poke(0x60, a);
            none
        }
        0xb4 => match a {
            0 => 0x1995_1204,
            1 => 3,
            2 => 0xbfc0_0108,
            5 => bus.peek(0x60) << 10,
            _ => 0,
        },
        // Set up already, or nothing on this console.
        0x45 | 0x54..=0x5e | 0x70..=0x77 | 0x90..=0x9b | 0x9e | 0xa2 | 0xa3 | 0xa7..=0xaa | 0xae | 0xb0..=0xb3 => 0,

        0x100 => {
            let at = bus.var(Var::BlocksAt);
            let end = at + ((a + 3) & !3);
            if end > BLOCKS_END {
                0
            } else {
                bus.set_var(Var::BlocksAt, end);
                0x8000_0000 + at
            }
        }
        0x101 => none,
        0x102 => {
            if a > 2 {
                0
            } else {
                let mode = 0x48 | c >> 4 & 1 | (!c & 1) << 8 | c >> 8 & 0x10;
                bus.write32(0x1f80_1104 + a * 16, 0);
                bus.write32(0x1f80_1108 + a * 16, b);
                bus.write32(0x1f80_1104 + a * 16, mode);
                1
            }
        }
        0x103 if a < 3 => bus.read16(0x1f80_1100 + a * 16) as u32,
        0x103 => 0,
        0x104 => {
            bus.irq_mask |= if a == 3 { 1 } else { 0x10 << (a & 3) };
            bus.set_line();
            (a < 3) as u32
        }
        0x105 => {
            bus.irq_mask &= !if a == 3 { 1 } else { 0x10 << (a & 3) };
            bus.set_line();
            1
        }
        0x106 => {
            if a < 3 {
                bus.write32(0x1f80_1100 + a * 16, 0);
            }
            (a < 3) as u32
        }
        0x107 => {
            deliver(bus, a, b);
            none
        }
        0x108 => match events(bus).position(|e| bus.peek(e + 4) == FREE) {
            Some(i) => {
                let e = bus.peek(0x120) + i as u32 * 0x1c;
                for (k, v) in [a, DISABLED, b, c, d].into_iter().enumerate() {
                    bus.poke(e + k as u32 * 4, v);
                }
                0xf100_0000 | i as u32
            }
            None => NONE,
        },
        0x109 | 0x10c | 0x10d => {
            if let Some(e) = event(bus, a) {
                let state = [FREE, 0, 0, BUSY, DISABLED][n as usize - 0x109];
                if n == 0x109 || bus.peek(e + 4) != FREE {
                    bus.poke(e + 4, state);
                }
            }
            1
        }
        0x10a | 0x10b => match event(bus, a).map(|e| (e, bus.peek(e + 4))) {
            Some((e, READY)) => {
                bus.poke(e + 4, BUSY);
                1
            }
            Some((_, BUSY)) if n == 0x10a => return bus.idle(cpu),
            _ => 0,
        },
        0x10e => {
            let base = bus.peek(0x110);
            match (0..bus.peek(0x114) / 0xc0).find(|i| bus.peek(base + i * 0xc0) == 0x1000) {
                Some(i) => {
                    let t = base + i * 0xc0;
                    bus.poke(t, 0x4000);
                    bus.poke(t + 4, 0x1000);
                    for (reg, v) in [(28, c), (29, b), (30, b), (32, a)] {
                        bus.poke(t + 8 + reg * 4, v);
                    }
                    0xff00_0000 | i
                }
                None => NONE,
            }
        }
        0x10f => {
            if let Some(t) = thread(bus, a) {
                bus.poke(t, 0x1000);
            }
            1
        }
        0x110 => {
            let Some(t) = thread(bus, a) else {
                cpu.r[V0] = 1;
                return;
            };
            cpu.r[V0] = 1;
            // As if an exception had happened at the return address.
            let sr = cpu.sr & !0x3f | cpu.sr << 2 & 0x3c;
            save_thread(bus, cpu, cpu.r[RA], sr);
            bus.poke(bus.peek(0x108), t);
            bus.now += 200;
            return return_from_exception(bus, cpu);
        }
        0x112 => {
            init_pads(bus, [a, c], [b, d]);
            1
        }
        0x113 => {
            start_pads(bus);
            1
        }
        0x114 => {
            stop_pads(bus);
            1
        }
        0x115 => {
            if a & !1 != 0x2000_0000 {
                0
            } else {
                let inner = Var::PadInner.at();
                init_pads(bus, [inner, inner + 0x24], [0x22; 2]);
                start_pads(bus);
                bus.set_var(Var::PadDest, b);
                2
            }
        }
        0x116 => pad_dr(bus),
        0x117 => return return_from_exception(bus, cpu),
        0x118 => {
            bus.set_var(Var::Hook, Var::ExitHook.at());
            Var::ExitHook.at()
        }
        0x119 => {
            bus.set_var(Var::Hook, a);
            none
        }
        0x120 => {
            undeliver(bus, a, b);
            none
        }
        // No characters without the original's chip.
        0x151 | 0x153 => NONE,
        0x156 => C_TABLE,
        0x157 => B_TABLE,
        0x15b => {
            let old = bus.var(Var::PadAck);
            bus.set_var(Var::PadAck, a);
            old
        }

        0x202 => {
            enqueue(bus, a, b);
            0
        }
        0x203 => if dequeue(bus, a, b) { b } else { 0 },
        0x20a => {
            let old = bus.item(Var::CounterAck, a & 3);
            bus.set_item(Var::CounterAck, a & 3, b);
            old
        }
        0x20d => {
            bus.set_item(Var::IrqAck, a & 15, b);
            none
        }
        0x21a => {
            bus.set_var(Var::FindFlags, a);
            none
        }
        0x21d => bus.var(Var::FindFlags),
        0x200 | 0x201 | 0x207..=0x209 | 0x20c | 0x20e..=0x21c => 0,
        _ => {
            let (table, n) = [("A", n), ("B", n.wrapping_sub(0x100)), ("C", n.wrapping_sub(0x200))][n as usize >> 8];
            bus.print_line(&format!("ezps: the kernel has no {table}({n:02X}h), called from {:08x}", cpu.r[RA]));
            0
        }
    };
    cpu.r[V0] = result;
}

const NONE: u32 = u32::MAX;
const GP0: u32 = 0x1f80_1810;
const GP1: u32 = 0x1f80_1814;

/// Words in a picture of `w` by `h`.
fn d_size(w: u32, h: u32) -> u32 {
    (w & 0xffff).wrapping_mul(h & 0xffff) / 2
}

fn thread(bus: &Bus, handle: u32) -> Option<u32> {
    let n = handle & 0xffff;
    (n * 0xc0 < bus.peek(0x114)).then(|| bus.peek(0x110) + n * 0xc0)
}

/// How long the drive needs for `bytes` at double speed.
fn reading_time(bytes: u32) -> u64 {
    CLOCK / 10 + bytes.div_ceil(2048) as u64 * CLOCK / 150
}
