//! The kernel's calls, made the way a program makes them: through the tables
//! in memory, with the processor running.

use super::*;
use crate::console::Console;
use crate::disc::{Disc, image};
use crate::sio::{Card, Input, button};

const HERE: u32 = 0x8001_0000;
const DATA: u32 = 0x8002_0000;

/// A program that does nothing, for ever.
fn exe() -> Vec<u8> {
    let mut exe = vec![0; 0x1000];
    exe[..8].copy_from_slice(b"PS-X EXE");
    for (at, v) in [(0x10, HERE), (0x18, HERE), (0x1c, 0x800), (0x30, 0x801f_ff00)] {
        exe[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    // b here; nop
    exe[0x800..0x804].copy_from_slice(&0x1000_ffffu32.to_le_bytes());
    exe
}

fn console() -> Console {
    Console::program(&exe(), None).unwrap()
}

fn step(c: &mut Console) {
    while c.bus.next <= c.bus.now {
        c.bus.events();
    }
    c.cpu.step(&mut c.bus);
}

/// Call function `n` and give its answer.
fn ask(c: &mut Console, n: u32, args: &[u32]) -> u32 {
    let sp = 0x801f_f000;
    for (i, &v) in args.iter().enumerate() {
        if i < 4 {
            c.cpu.r[A0 + i] = v;
        } else {
            c.bus.poke(sp + i as u32 * 4, v);
        }
    }
    c.cpu.r[SP] = sp;
    c.cpu.r[RA] = HERE;
    c.cpu.r[9] = n & 0xff;
    c.cpu.jump([0xa0, 0xb0, 0xc0][n as usize >> 8]);
    for _ in 0..20_000_000 {
        step(c);
        if c.cpu.pc == HERE {
            return c.cpu.r[V0];
        }
    }
    panic!("function {n:x} does not come back; it is at {:08x}", c.cpu.pc);
}

fn put(c: &mut Console, at: u32, text: &str) -> u32 {
    c.bus.poke_bytes(at, text.as_bytes());
    c.bus.poke8(at + text.len() as u32, 0);
    at
}

/// Wait for `n` pictures.
fn wait(c: &mut Console, n: u32) {
    for _ in 0..n {
        c.run_frame();
    }
    // The interrupt that comes with the last one.
    for _ in 0..3000 {
        step(c);
    }
}

#[test]
fn a_game_finds_the_drive_ready_to_interrupt() {
    // The games' disc library does not turn it on for its first command.
    assert_eq!(console().bus.cd.mask, 0x1f);
}

#[test]
fn memory_is_given_and_taken_back() {
    let mut c = console();
    assert_eq!(ask(&mut c, 0x33, &[16]), 0, "there is no heap yet");
    ask(&mut c, 0x39, &[DATA, 0x100]);
    let a = ask(&mut c, 0x33, &[0x30]);
    let b = ask(&mut c, 0x33, &[0x31]);
    assert!(a >= DATA && b >= a + 0x34, "{a:x} {b:x}");
    assert_eq!(ask(&mut c, 0x33, &[0x100]), 0);
    ask(&mut c, 0x34, &[a]);
    ask(&mut c, 0x34, &[b]);
    assert_eq!(ask(&mut c, 0x33, &[0xf0]), a, "the free blocks were joined");
}

#[test]
fn printing_follows_the_original() {
    let mut c = console();
    let f = put(&mut c, DATA, "%d %5d|%-5d|%05d %x %X %s %c%% %.3d %2-d|%u");
    let s = put(&mut c, DATA + 0x100, "text");
    ask(&mut c, 0x3f, &[f, -5i32 as u32, 42, 42, 42, 0xbeef, 0xbeef, s, 65, 7, 8, u32::MAX]);
    assert_eq!(String::from_utf8_lossy(&c.bus.tty), "-5    42|42   |00042 beef BEEF text A% 007 8 |4294967295");
}

#[test]
fn text_functions() {
    let mut c = console();
    let a = put(&mut c, DATA, "one two");
    let b = put(&mut c, DATA + 0x100, "one");
    assert_eq!(ask(&mut c, 0x1b, &[a]), 7);
    assert!(ask(&mut c, 0x17, &[a, b]) as i32 > 0);
    assert_eq!(ask(&mut c, 0x18, &[a, b, 3]), 0);
    assert_eq!(ask(&mut c, 0x1e, &[a, b't' as u32]), a + 4);
    let space = put(&mut c, DATA + 0x200, " ");
    assert_eq!(ask(&mut c, 0x23, &[a, space]), a);
    assert_eq!(ask(&mut c, 0x23, &[0, space]), a + 4);
    assert_eq!(ask(&mut c, 0x23, &[0, space]), 0);
    let n = put(&mut c, DATA, " -0x1Fz");
    assert_eq!(ask(&mut c, 0x10, &[n]) as i32, -31);
}

#[test]
fn an_event_is_marked_or_calls_back() {
    let mut c = console();
    let marked = ask(&mut c, 0x108, &[0xf300_0001, 4, 0x2000, 0]);
    // addiu v1, v1, 1 at every call: count them in memory.
    let func = DATA;
    c.bus.put_code(func, &[lui(8, 0x8002), lw(9, 8, 0x100), NOP, addiu(9, 9, 1), sw(9, 8, 0x100), JR_RA, NOP]);
    let called = ask(&mut c, 0x108, &[0xf300_0001, 4, 0x1000, func]);
    assert_eq!((marked >> 16, called), (0xf100, marked + 1));
    ask(&mut c, 0x107, &[0xf300_0001, 4]);
    assert_eq!(ask(&mut c, 0x10b, &[marked]), 0, "it was not enabled");
    ask(&mut c, 0x10c, &[marked]);
    ask(&mut c, 0x10c, &[called]);
    for _ in 0..2 {
        ask(&mut c, 0x107, &[0xf300_0001, 4]);
    }
    assert_eq!(ask(&mut c, 0x10b, &[marked]), 1);
    assert_eq!(ask(&mut c, 0x10b, &[marked]), 0, "once is once");
    assert_eq!(c.bus.peek(DATA + 0x100), 2);
}

/// The vertical blank goes through the exception handler and its chains.
#[test]
fn an_interrupt_becomes_an_event_and_disturbs_nothing() {
    let mut c = console();
    let e = ask(&mut c, 0x108, &[0xf200_0003, 2, 0x2000, 0]);
    ask(&mut c, 0x10c, &[e]);
    ask(&mut c, 0x104, &[3]);
    for (i, r) in c.cpu.r.iter_mut().enumerate().skip(1) {
        if !matches!(i, 26 | 27) {
            *r = i as u32 * 0x0101_0101;
        }
    }
    let before = c.cpu.r;
    wait(&mut c, 2);
    assert_eq!(c.cpu.r[1..26], before[1..26]);
    assert_eq!(c.cpu.r[27..], before[27..]);
    assert_eq!(c.cpu.pc & !7, HERE);
    assert_eq!(ask(&mut c, 0x10a, &[e]), 1);
    // And waiting for one works too.
    let start = c.bus.now;
    assert_eq!(ask(&mut c, 0x10a, &[e]), 1);
    assert!(c.bus.now - start < 600_000 && c.bus.now > start + 1000);
}

/// The pieces that games write into the handler, from psx-spx.
#[test]
fn a_patched_handler_still_works() {
    let mut c = console();
    assert_eq!(ask(&mut c, 0x156, &[]), C_TABLE);
    let handler = c.bus.peek(C_TABLE + 6 * 4);
    c.bus.put_code(
        handler + 0x28,
        &[0xaf41_0004, 0xaf42_0008, 0x4002_6800, 0xaf43_000c, 0x4003_7000, 0xaf5f_007c, 0],
    );
    // A light gun's own function: it counts.
    let func = DATA;
    c.bus.put_code(func, &[lui(8, 0x8002), lw(9, 8, 0x100), NOP, addiu(9, 9, 1), sw(9, 8, 0x100), JR_RA, NOP]);
    c.bus.put_code(handler + 0x80, &[lui(2, 0x8002), addiu(2, 2, 0), 0x0040_f809, NOP]);
    let early = c.bus.peek(handler + 0x70) << 16 | c.bus.peek(handler + 0x74) & 0xffff;
    c.bus.put_code(early + 0x28, &[u32::MAX; 5]);
    let b = ask(&mut c, 0x157, &[]);
    let pads = c.bus.peek(b + 0x5b * 4);
    for at in [0x3d8, 0x4dc, 0x594, 0x62c, 0x9c8, 0x1988] {
        c.bus.put_code(pads + at, &[u32::MAX; 4]);
    }
    ask(&mut c, 0x104, &[3]);
    c.cpu.r[17] = 0x1234;
    wait(&mut c, 3);
    assert_eq!((c.cpu.r[17], c.cpu.pc & !7), (0x1234, HERE));
    assert_eq!(c.bus.peek(DATA + 0x100), 3);
}

#[test]
fn threads_take_turns() {
    let mut c = console();
    // The other thread stores 7 and goes back: ChangeTh(FF000000h).
    c.bus.put_code(
        DATA,
        &[addiu(8, 0, 7), lui(10, 0x8002), sw(8, 10, 0x100), lui(4, 0xff00), addiu(9, 0, 0x10), addiu(10, 0, 0xb0), 0x0140_f809, NOP, 0x1000_ffff, NOP],
    );
    let t = ask(&mut c, 0x10e, &[DATA, 0x801e_0000, 0]);
    assert_eq!(t, 0xff00_0001);
    c.cpu.r[20] = 0x55aa;
    assert_eq!(ask(&mut c, 0x110, &[t]), 1);
    assert_eq!((c.bus.peek(DATA + 0x100), c.cpu.r[20]), (7, 0x55aa));
    assert_eq!(ask(&mut c, 0x10e, &[DATA, 0, 0]), 0xff00_0002);
    ask(&mut c, 0x10f, &[t]);
    assert_eq!(ask(&mut c, 0x10e, &[DATA, 0, 0]), t);
}

#[test]
fn it_sorts_with_the_programs_own_comparison() {
    let mut c = console();
    // lw v0, (a0); lw v1, (a1); nop; jr ra; subu v0, v0, v1
    c.bus.put_code(DATA, &[lw(2, 4, 0), lw(3, 5, 0), NOP, JR_RA, 0x0043_1023]);
    let list = [5, 3, 9, 1, 1, 8, 0, 7, 2];
    c.bus.put_code(DATA + 0x100, &list);
    ask(&mut c, 0x31, &[DATA + 0x100, 9, 4, DATA]);
    let mut sorted = list;
    sorted.sort_unstable();
    assert_eq!((0..9).map(|i| c.bus.peek(DATA + 0x100 + i * 4)).collect::<Vec<_>>(), sorted);
}

#[test]
fn pads_are_read_at_every_blank() {
    let mut c = console();
    let (one, two) = (DATA, DATA + 0x40);
    ask(&mut c, 0x112, &[one, 0x22, two, 0x22]);
    ask(&mut c, 0x113, &[]);
    c.set_input(0, Input { buttons: button::START | button::CROSS, ..Input::default() });
    wait(&mut c, 2);
    let bytes = [0, 1, 2, 3].map(|i| c.bus.peek8(one + i));
    assert_eq!(bytes, [0, 0x41, 0xf7, 0xbf]);
    assert_eq!(c.bus.peek8(two), 0xff, "nothing is in the second socket");
}

#[test]
fn files_on_a_disc() {
    let long: Vec<u8> = (0..5000u32).map(|i| (i / 3) as u8).collect();
    let disc = Disc::from_bytes(image(&[("DATA.BIN;1", &long), ("PSX.EXE;1", &exe())])).unwrap();
    let mut c = Console::new(Some(disc), None).unwrap();
    let name = put(&mut c, DATA, "cdrom:\\DATA.BIN;1");
    let fd = ask(&mut c, 0x00, &[name, 1]);
    assert_eq!(fd, 2);
    assert_eq!(ask(&mut c, 0x01, &[fd, 2048, 0]), 2048);
    let start = c.bus.now;
    assert_eq!(ask(&mut c, 0x02, &[fd, DATA + 0x1000, 2048]), 2048);
    assert!(c.bus.now - start > CLOCK / 150, "a drive takes its time");
    assert!((0..2048).all(|i| c.bus.peek8(DATA + 0x1000 + i) == long[2048 + i as usize]));
    assert_eq!(ask(&mut c, 0x04, &[fd]), fd);
    assert_eq!(ask(&mut c, 0x02, &[fd, DATA, 2048]), NONE);
    let missing = put(&mut c, DATA, "cdrom:\\NO.BIN;1");
    assert_eq!(ask(&mut c, 0x00, &[missing, 1]), NONE);
    assert_eq!(ask(&mut c, 0x154, &[]), 2);
    let all = put(&mut c, DATA, "cdrom:\\D*");
    assert_eq!(ask(&mut c, 0x142, &[all, DATA + 0x100]), DATA + 0x100);
    assert_eq!((c.bus.text(DATA + 0x100), c.bus.peek(DATA + 0x118)), (b"DATA.BIN;1".to_vec(), 5000));
    assert_eq!(ask(&mut c, 0x143, &[DATA + 0x100]), 0);
}

#[test]
fn files_on_a_memory_card() {
    let mut c = console();
    c.bus.sio.cards[0].insert(Card::blank());
    let name = put(&mut c, DATA, "bu00:BASLUS-00000GAME");
    assert_eq!(ask(&mut c, 0x00, &[name, 1]), NONE);
    let fd = ask(&mut c, 0x00, &[name, 0x200 | 2 << 16]);
    assert_eq!(fd, 2);
    for i in 0..128 {
        c.bus.poke8(DATA + 0x100 + i, i as u8);
    }
    // Across the end of the first block.
    ask(&mut c, 0x01, &[fd, 0x1f80, 0]);
    assert_eq!(ask(&mut c, 0x03, &[fd, DATA + 0x100, 128]), 128);
    assert_eq!(ask(&mut c, 0x03, &[fd, DATA + 0x100, 128]), 128);
    ask(&mut c, 0x04, &[fd]);
    let fd = ask(&mut c, 0x00, &[name, 1]);
    ask(&mut c, 0x01, &[fd, 0x2000, 0]);
    assert_eq!(ask(&mut c, 0x02, &[fd, DATA + 0x200, 128]), 128);
    assert_eq!(c.bus.peek(DATA + 0x204), 0x0706_0504);
    ask(&mut c, 0x04, &[fd]);

    let all = put(&mut c, DATA + 0x40, "bu00:*");
    assert_eq!(ask(&mut c, 0x142, &[all, DATA + 0x300]), DATA + 0x300);
    assert_eq!(c.bus.text(DATA + 0x300), b"BASLUS-00000GAME");
    assert_eq!(c.bus.peek(DATA + 0x318), 0x4000);
    assert_eq!(ask(&mut c, 0x143, &[DATA + 0x300]), 0);
    assert_eq!(ask(&mut c, 0x145, &[name]), 1);
    assert_eq!(ask(&mut c, 0x142, &[all, DATA + 0x300]), 0);
    assert_eq!(ask(&mut c, 0x146, &[name]), 1);
    assert_eq!(ask(&mut c, 0x142, &[all, DATA + 0x300]), DATA + 0x300);
    // Fifteen blocks are all there are.
    let big = put(&mut c, DATA + 0x60, "bu00:BIG");
    assert_eq!(ask(&mut c, 0x00, &[big, 0x200 | 14 << 16]), NONE);
    assert_eq!(ask(&mut c, 0x154, &[]), 0x1c);
}

#[test]
fn a_card_says_how_it_went() {
    let mut c = console();
    let open = |c: &mut Console, class: u32, spec: u32| {
        let e = ask(c, 0x108, &[class, spec, 0x2000, 0]);
        ask(c, 0x10c, &[e]);
        e
    };
    let (done, new, none) = (open(&mut c, 0xf400_0001, 4), open(&mut c, 0xf400_0001, 0x2000), open(&mut c, 0xf400_0001, 0x100));
    let low = open(&mut c, 0xf000_0011, 4);
    ask(&mut c, 0x14a, &[1]);
    ask(&mut c, 0x14b, &[]);
    let told = |c: &mut Console| {
        wait(c, 1);
        [done, new, none, low].map(|e| ask(c, 0x10b, &[e]))
    };
    ask(&mut c, 0xab, &[0]);
    assert_eq!(told(&mut c), [0, 0, 1, 0]);
    c.bus.sio.cards[0].insert(Card::blank());
    ask(&mut c, 0xab, &[0]);
    assert_eq!(told(&mut c), [0, 1, 0, 0]);
    ask(&mut c, 0xaf, &[0]);
    assert_eq!(told(&mut c), [0, 0, 0, 1]);
    ask(&mut c, 0xab, &[0]);
    assert_eq!(told(&mut c), [1, 0, 0, 1]);
    assert_eq!(ask(&mut c, 0x14f, &[0, 0, DATA]), 1);
    assert_eq!(told(&mut c), [0, 0, 0, 1]);
    assert_eq!(c.bus.peek16(DATA), u16::from_le_bytes(*b"MC"));
}

/// A state holds everything: the console goes on the same way from it.
#[test]
fn a_state_holds_everything() {
    let mut c = console();
    ask(&mut c, 0x112, &[DATA, 0x22, DATA + 0x40, 0x22]);
    ask(&mut c, 0x113, &[]);
    c.bus.sio.cards[0].insert(Card::blank());
    wait(&mut c, 3);
    let state = c.save_state();
    let mut other = console();
    // Cards are not taken from a state.
    other.bus.sio.cards[0].insert(Card::blank());
    other.load_state(&state).unwrap();
    assert!(other.save_state() == state);
    for _ in 0..5 {
        c.run_frame();
        other.run_frame();
    }
    assert!(c.save_state() == other.save_state());
    let before = c.save_state();
    assert!(c.load_state(&state[..state.len() / 2]).is_err());
    assert!(c.save_state() == before, "a broken state changes nothing");
}
