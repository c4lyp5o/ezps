//! The GTE against what a console answered: `tests/data/gte_console.bin`, cut
//! from the gte-fuzz log of ps1-tests by `tools/gte_sample.py`.

use ezps::gte::Gte;

#[test]
fn every_command_answers_as_the_console_did() {
    let data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/gte_console.bin")).unwrap();
    let words: Vec<u32> = data.as_chunks().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
    let mut failed = std::collections::BTreeMap::new();
    let cases = words.as_chunks::<129>().0;
    for (n, case) in cases.iter().enumerate() {
        let mut gte = Gte::default();
        for i in 0..32 {
            gte.set_data(i, case[i]);
            gte.set_control(i, case[32 + i]);
        }
        let op = case[64];
        if op != 0 {
            gte.command(op);
        }
        let wrong: Vec<_> = (0..64)
            .filter_map(|i| {
                let got = if i < 32 { gte.data(i) } else { gte.control(i - 32) };
                (got != case[65 + i]).then(|| format!("r{i} {got:08x}, not {:08x}", case[65 + i]))
            })
            .collect();
        if !wrong.is_empty() {
            failed.entry(op & 0x3f).or_insert((0, format!("case {n}, {op:08x}: {}", wrong.join(", ")))).0 += 1;
        }
    }
    for (op, (n, first)) in &failed {
        println!("{op:02x}: {n} failed. {first}");
    }
    println!("{} cases", cases.len());
    assert!(failed.is_empty());
}
