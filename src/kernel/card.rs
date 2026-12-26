//! Memory cards: the low-level calls, and the file system on them.

use super::*;

const BLOCK: u32 = 0x2000;

/// The slot that a port number means.
fn slot(port: u32) -> u32 {
    port >> 4 & 1
}

const CARD: u32 = 0xf000_0011;
const DEVICE: u32 = 0xf400_0001;

const DONE: u32 = 4;
const TIME_OUT: u32 = 0x100;
const NEW: u32 = 0x2000;
const FAILED: u32 = 0x8000;
/// Bits of [`Var::CardEvent`] above the spec: who is told.
const TELL_CARD: u32 = 1 << 16;
const TELL_DEVICE: u32 = 1 << 17;
const TELL_FILE: u32 = 1 << 18;

/// Say at the next vertical blank how something went.
fn finish(bus: &mut Bus, slot: u32, what: u32) {
    bus.set_item(Var::CardEvent, slot, what);
}

pub fn finish_file(bus: &mut Bus, slot: u32, fd: u32, ok: bool) {
    let what = if ok { DONE } else { FAILED };
    finish(bus, slot, what | TELL_DEVICE | TELL_FILE | fd << 20);
}

pub fn deliver_waiting(bus: &mut Bus) {
    for slot in 0..2 {
        let v = bus.item(Var::CardEvent, slot);
        if v == 0 {
            continue;
        }
        bus.set_item(Var::CardEvent, slot, 0);
        let spec = v & 0xffff;
        bus.set_item(Var::CardStatus, slot, if spec == TIME_OUT { 0x11 } else if spec == DONE { 1 } else { 0x21 });
        for (bit, class) in [(TELL_CARD, CARD), (TELL_DEVICE, DEVICE), (TELL_FILE, v >> 20 & 15)] {
            if v & bit != 0 {
                deliver(bus, class, spec);
            }
        }
    }
}

pub fn call(bus: &mut Bus, cpu: &mut Cpu, n: u32) {
    let [a, b, c] = [0, 1, 2].map(|i| cpu.r[A0 + i]);
    let port = slot(a);
    let there = !bus.sio.cards[port as usize].data.is_empty();
    cpu.r[V0] = match n {
        // _card_info: is there a card, and is it another one?
        0xab | 0x14d => {
            let card = &bus.sio.cards[port as usize];
            let what = if !there {
                TIME_OUT
            } else if card.is_new() {
                NEW
            } else {
                DONE
            };
            finish(bus, port, what | TELL_CARD | TELL_DEVICE);
            1
        }
        // _card_load
        0xac => {
            let what = if !there {
                TIME_OUT
            } else if !formatted(bus, port) {
                NEW
            } else {
                DONE
            };
            finish(bus, port, what | TELL_DEVICE);
            1
        }
        // _card_clear: the card is known from now on.
        0xaf => {
            bus.sio.cards[port as usize].seen();
            finish(bus, port, if there { DONE } else { TIME_OUT } | TELL_CARD);
            1
        }
        0x14a => {
            bus.set_var(Var::PadEnabled, a);
            0
        }
        0x14b => {
            start_pads(bus);
            1
        }
        0x14c => {
            stop_pads(bus);
            1
        }
        0x14e | 0x14f => {
            if b > 0x400 {
                0
            } else {
                let mut what = if there { DONE } else { TIME_OUT };
                if there && b < 0x400 && c != 0 {
                    if n == 0x14e {
                        let data: Vec<u8> = (0..128).map(|i| bus.peek8(c + i)).collect();
                        bus.sio.cards[port as usize].write_sector(b as usize, &data);
                    } else {
                        let data = bus.sio.cards[port as usize].data[b as usize * 128..][..128].to_vec();
                        bus.poke_bytes(c, &data);
                    }
                } else if there && b == 0x400 {
                    what = FAILED;
                }
                bus.set_item(Var::CardStatus, port, if n == 0x14e { 4 } else { 2 });
                finish(bus, port, what | TELL_CARD);
                1
            }
        }
        0x150 => {
            for card in &mut bus.sio.cards {
                card.seen();
            }
            0
        }
        0x15c => bus.item(Var::CardStatus, a & 1).max(1),
        0x15d => {
            if bus.item(Var::CardEvent, a & 1) != 0 {
                return bus.idle(cpu);
            }
            bus.item(Var::CardStatus, a & 1).max(1)
        }
        _ => 0,
    };
}

// ---- the directory -----------------------------------------------------------

pub fn formatted(bus: &Bus, slot: u32) -> bool {
    bus.sio.cards[slot as usize].data.starts_with(b"MC")
}

/// Entry `block` (1 to 15) of the directory.
fn entry(bus: &Bus, slot: u32, block: u32) -> [u8; 128] {
    bus.sio.cards[slot as usize].data[block as usize * 128..][..128].try_into().unwrap()
}

fn put_entry(bus: &mut Bus, slot: u32, block: u32, mut e: [u8; 128]) {
    e[127] = e[..127].iter().fold(0, |a, b| a ^ b);
    bus.sio.cards[slot as usize].write_sector(block as usize, &e);
}

fn name(e: &[u8; 128]) -> &[u8] {
    e[10..31].split(|&c| c == 0).next().unwrap()
}

/// `?` is any letter, and `*` is anything from there on.
fn matches(pattern: &[u8], name: &[u8]) -> bool {
    for (i, &p) in pattern.iter().enumerate() {
        match (p, name.get(i)) {
            (b'*', _) => return true,
            (b'?', Some(_)) => {}
            (p, Some(&c)) if p == c => {}
            _ => return false,
        }
    }
    pattern.len() == name.len()
}

pub struct Found {
    pub block: u32,
    pub size: u32,
    pub name: Vec<u8>,
    pub deleted: bool,
}

/// The first file from block `from` on whose name fits.
pub fn find(bus: &Bus, slot: u32, pattern: &[u8], from: u32, deleted: bool) -> Option<Found> {
    if !formatted(bus, slot) {
        return None;
    }
    (from.max(1)..16).find_map(|block| {
        let e = entry(bus, slot, block);
        let state = if deleted { 0xa1 } else { 0x51 };
        (e[0] == state && matches(pattern, name(&e))).then(|| Found {
            block,
            size: u32::from_le_bytes(e[4..8].try_into().unwrap()),
            name: name(&e).to_vec(),
            deleted,
        })
    })
}

/// The blocks of the file that starts at `block`.
fn chain(bus: &Bus, slot: u32, block: u32) -> Vec<u32> {
    let mut out = vec![block];
    while out.len() < 15 {
        let e = entry(bus, slot, *out.last().unwrap());
        let next = u16::from_le_bytes([e[8], e[9]]) as u32 + 1;
        if next > 15 {
            break;
        }
        out.push(next);
    }
    out
}

pub fn create(bus: &mut Bus, slot: u32, file: &[u8], blocks: u32) -> Option<Found> {
    let free: Vec<u32> = (1..16).filter(|&b| entry(bus, slot, b)[0] & 0xf0 == 0xa0).take(blocks as usize).collect();
    if blocks == 0 || free.len() < blocks as usize {
        return None;
    }
    for (i, &block) in free.iter().enumerate() {
        let mut e = [0; 128];
        let last = i + 1 == free.len();
        e[0] = if i == 0 { 0x51 } else if last { 0x53 } else { 0x52 };
        let next = if last { 0xffff } else { free[i + 1] as u16 - 1 };
        e[8..10].copy_from_slice(&next.to_le_bytes());
        if i == 0 {
            e[4..8].copy_from_slice(&(blocks * BLOCK).to_le_bytes());
            let n = file.len().min(20);
            e[10..10 + n].copy_from_slice(&file[..n]);
        }
        put_entry(bus, slot, block, e);
    }
    find(bus, slot, file, free[0], false)
}

/// Delete a file, or bring a deleted one back.
pub fn set_deleted(bus: &mut Bus, slot: u32, f: &Found, deleted: bool) {
    for block in chain(bus, slot, f.block) {
        let mut e = entry(bus, slot, block);
        e[0] = e[0] & 0x0f | if deleted { 0xa0 } else { 0x50 };
        put_entry(bus, slot, block, e);
    }
}

pub fn rename(bus: &mut Bus, slot: u32, f: &Found, to: &[u8]) {
    let mut e = entry(bus, slot, f.block);
    e[10..31].fill(0);
    let n = to.len().min(20);
    e[10..10 + n].copy_from_slice(&to[..n]);
    put_entry(bus, slot, f.block, e);
}

pub fn format(bus: &mut Bus, slot: u32) -> bool {
    if bus.sio.cards[slot as usize].data.is_empty() {
        return false;
    }
    let blank = crate::sio::Card::blank();
    for sector in 0..64 {
        bus.sio.cards[slot as usize].write_sector(sector, &blank[sector * 128..][..128]);
    }
    true
}

/// Move `len` bytes between memory and a file, 128 at a time.
pub fn transfer(bus: &mut Bus, slot: u32, block: u32, pos: u32, len: u32, memory: u32, write: bool) {
    let blocks = chain(bus, slot, block);
    for i in (0..len).step_by(128) {
        let at = pos + i;
        let Some(&b) = blocks.get((at / BLOCK) as usize) else { break };
        let sector = (b * BLOCK + at % BLOCK) as usize / 128;
        if write {
            let data: Vec<u8> = (0..128).map(|k| bus.peek8(memory + i + k)).collect();
            bus.sio.cards[slot as usize].write_sector(sector, &data);
        } else {
            let data = bus.sio.cards[slot as usize].data[sector * 128..][..128].to_vec();
            bus.poke_bytes(memory + i, &data);
        }
    }
}
