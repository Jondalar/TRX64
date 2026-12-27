//! A cartridge attached from a raw `.bin` with its type named must come back from a `.c64re`
//! as that type. The bytes do not say it, so the checkpoint has to.
//!
//! Synthetic images only, no ROM needed.
//!
//! Run: cargo test -p trx64-core --test cart_bin_checkpoint_gate

use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::cart::{resolve_cart_type, CartType, MapperType};
use trx64_core::native_snapshot::{read_native_snapshot, write_native_snapshot, WriteNativeSnapshotArgs};
use trx64_core::Machine;

/// Every type a `.bin` can be attached as, by the name for `--cart-type`, and its 8K halves.
const TYPES: [(&str, u8); 16] = [
    ("8k", 1),
    ("16k", 2),
    ("ultimax", 2),
    ("ocean", 8),
    ("magicdesk", 8),
    ("magicdesk16", 8),
    ("action-replay", 4),
    ("easyflash", 8),
    ("easyflashxl", 8),
    ("easyflash3", 8),
    ("gmod2", 8),
    ("gmod4", 8),
    ("gmod4-rev1", 8),
    ("megabyter", 8),
    ("twomegabyter", 8),
    ("c64megacart", 8),
];

fn through_a_file(m: &mut Machine) -> serde_json::Value {
    let bytes = m.cartridge_image.as_ref().unwrap().raw_bytes.clone();
    let flash = m.cartridge.as_mut().unwrap().writable_image(0);
    let checkpoint = capture_runtime_checkpoint(m, "", "", None, None, Some(&bytes), flash.as_deref());
    let file = write_native_snapshot(WriteNativeSnapshotArgs {
        checkpoint,
        schema_version: 1,
        media: vec![],
        runtime_version: "trx64/bin-test".into(),
        machine_model: "c64-pal".into(),
        provenance: None,
        pc: 0,
        cycle: 0,
    });
    read_native_snapshot(&file).expect("read the file back").checkpoint
}

#[test]
fn a_bin_comes_back_as_the_type_it_was_attached_as() {
    let mut bad = vec![];
    for (name, halves) in TYPES {
        let CartType::Forced(ty) = resolve_cart_type(name).unwrap() else { panic!("{name} names no type") };
        let bin: Vec<u8> = (0..halves).flat_map(|h| vec![h; 0x2000]).collect();
        let mut m = Machine::new();
        m.attach_cart_typed(&bin, "test.bin", CartType::Forced(ty)).expect("attach");
        let cp = through_a_file(&mut m);
        let mut back = Machine::new();
        restore_runtime_checkpoint(&mut back, &cp).expect("restore");
        let got = back.cartridge.as_ref().unwrap().mapper_type();
        if got != ty {
            bad.push(format!("{ty:?} came back as {got:?}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// A self-configuring cartridge has no type yet and stays one, as in an older checkpoint.
#[test]
fn a_bin_without_a_type_stays_self_configuring() {
    let bin: Vec<u8> = (0..8u8).flat_map(|h| vec![h; 0x2000]).collect();
    let mut m = Machine::new();
    m.attach_cart_typed(&bin, "test.bin", CartType::Auto).expect("attach");
    let cp = through_a_file(&mut m);
    let mut back = Machine::new();
    restore_runtime_checkpoint(&mut back, &cp).expect("restore");
    assert_eq!(back.cartridge.as_ref().unwrap().mapper_type(), MapperType::SelfConfig);
}
