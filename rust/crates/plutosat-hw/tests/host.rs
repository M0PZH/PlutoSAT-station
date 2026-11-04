//! Host tests: a fake sysfs / dev tree (regular files stand in for
//! /dev/uioN, which mmap like the real thing), the mock register region,
//! DMA copies and the axi_dmac driver against a small device model.

use plutosat_hw::dma::reg as dr;
use plutosat_hw::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tmpdir(tag: &str) -> Tmp {
    let d = std::env::temp_dir().join(format!("plutosat-hw-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Tmp(d)
}

fn w(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn page() -> usize {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

/// uio0 "other", uio3 "dvbs2-rx" with maps regs (1 page), dmac (1 page),
/// buffer (4 pages), and with `llrq` map3 (a 2 MB region the PL uses)
fn fake_tree(d: &Path) -> SysRoot {
    fake_tree_maps(d, false)
}

fn fake_tree_maps(d: &Path, llrq: bool) -> SysRoot {
    let root = SysRoot { sys: d.join("sys"), dev: d.join("dev"), debugfs: d.join("debug") };
    w(&root.sys.join("class/uio/uio0/name"), "other\n");
    let u = root.sys.join("class/uio/uio3");
    w(&u.join("name"), "dvbs2-rx\n");
    let p = page();
    for (k, (addr, size)) in [(0x7c510000u64, p), (0x7c490000, p), (0x3ef00000, 4 * p)].iter().enumerate() {
        w(&u.join(format!("maps/map{k}/addr")), &format!("0x{addr:08x}\n"));
        w(&u.join(format!("maps/map{k}/size")), &format!("0x{size:08x}\n"));
        w(&u.join(format!("maps/map{k}/offset")), "0x0\n");
        w(&u.join(format!("maps/map{k}/name")), "dvbs2-rx@7c510000\n");
    }
    if llrq {
        w(&u.join("maps/map3/addr"), "0x3e800000\n");
        w(&u.join("maps/map3/size"), "0x00200000\n");
        w(&u.join("maps/map3/offset"), "0x0\n");
        w(&u.join("maps/map3/name"), "dvbs2-llr-buffer\n");
    }
    std::fs::create_dir_all(&root.dev).unwrap();
    // map k is at file offset k * page: 2 + 4 pages
    let f = std::fs::File::create(root.dev.join("uio3")).unwrap();
    f.set_len((6 * p) as u64).unwrap();
    std::fs::File::create(root.dev.join("uio0")).unwrap();
    // the ID register of dvbs2-rx (core 2.0: the shared bank's; slot 0's bank
    // at 0x004 reads the same, and a 1.x core aliases 0x204 to it)
    let mut data = std::fs::read(root.dev.join("uio3")).unwrap();
    let id = regs::dvbs2_rx::CORE.id_offset;
    data[id..id + 4].copy_from_slice(&0x4456_5232u32.to_le_bytes());
    std::fs::write(root.dev.join("uio3"), data).unwrap();
    root
}

#[test]
fn uio_discovery_maps_and_lock() {
    let t = tmpdir("uio");
    let root = fake_tree(&t.0);
    assert_eq!(Uio::find(&root, "dvbs2-rx"), Some(3));
    assert_eq!(Uio::find(&root, "nope"), None);
    assert!(matches!(Uio::open_in(&root, "nope", LockMode::TryExclusive), Err(Error::NotFound(_))));

    let dev = CoreDev::open_in(&root, &regs::dvbs2_rx::CORE, LockMode::TryExclusive).unwrap();
    assert_eq!(dev.uio.index, 3);
    // a 1.x device tree: no map3 (the core's register map lists 4)
    assert_eq!(dev.uio.maps().len(), 3);
    assert_eq!(dev.uio.maps()[2].addr, 0x3ef00000);
    assert_eq!(dev.uio.maps()[2].size, 4 * page());
    assert_eq!(regs::dvbs2_rx::CORE.maps.len(), 4);
    match dev.map_info("llrq") {
        Err(Error::Invalid(m)) => assert!(m.contains("no map 3 (llrq)"), "{m}"),
        r => panic!("expected no llrq map, got {r:?}"),
    }
    assert!(dev.map("llrq").is_err());

    // a second open of the same core is refused while the first holds it
    match Uio::open_in(&root, "dvbs2-rx", LockMode::TryExclusive) {
        Err(Error::Busy(m)) => assert!(m.contains("in use"), "{m}"),
        Err(e) => panic!("expected Busy, got {e}"),
        Ok(_) => panic!("expected Busy, got the device"),
    }
    // ... but inspection without the lock works
    Uio::open_in(&root, "dvbs2-rx", LockMode::None).unwrap();

    // registers and buffer go to the right file offsets
    dev.wr(regs::dvbs2_rx::SCRATCH, 0x1234_5678);
    let buf = dev.map("buffer").unwrap();
    let phys = buf.phys();
    let b = DmaBuf::new(buf, phys);
    b.copy_in(8, b"hello, DMA!");
    let mut o = [0u8; 11];
    b.copy_out(8, &mut o);
    assert_eq!(&o, b"hello, DMA!");
    drop(b);
    drop(dev);
    let data = std::fs::read(root.dev.join("uio3")).unwrap();
    let sc = regs::dvbs2_rx::SCRATCH.offset;
    assert_eq!(&data[sc..sc + 4], &0x1234_5678u32.to_le_bytes());
    assert_eq!(&data[2 * page() + 8..2 * page() + 19], b"hello, DMA!");

    // lock released with the device
    Uio::open_in(&root, "dvbs2-rx", LockMode::TryExclusive).unwrap();

    // wrong ID
    let mut data = std::fs::read(root.dev.join("uio3")).unwrap();
    data[regs::dvbs2_rx::CORE.id_offset] = 0;
    std::fs::write(root.dev.join("uio3"), data).unwrap();
    assert!(matches!(
        CoreDev::open_in(&root, &regs::dvbs2_rx::CORE, LockMode::TryExclusive),
        Err(Error::BadId { .. })
    ));
}

#[test]
fn uio_map3_of_a_2_0_device_tree() {
    let t = tmpdir("uio-llrq");
    let root = fake_tree_maps(&t.0, true);
    let dev = CoreDev::open_in(&root, &regs::dvbs2_rx::CORE, LockMode::TryExclusive).unwrap();
    assert_eq!(dev.uio.maps().len(), 4);
    let q = dev.map_info("llrq").unwrap();
    assert_eq!((q.index, q.addr, q.size), (3, 0x3e80_0000, 0x20_0000));
    assert_eq!(q.size, regs::dvbs2_rx::LLRQ_BYTES as usize);
}

#[test]
fn dma_copies_use_aligned_words_only() {
    let m = Arc::new(MockRegs::new(256));
    let b = DmaBuf::new(m.clone(), 0x3f00_0000);
    let data: Vec<u8> = (0..37u8).collect();
    for off in [0usize, 4, 8, 12] {
        m.clear_log();
        b.copy_in(off, &data);
        // the mock asserts 4-byte alignment; 64-bit accesses (default impl)
        // are split into 32-bit ones, so check the 8-byte-aligned part used
        // write64 by looking at the order: all accesses aligned
        for op in m.log() {
            match op {
                MockOp::Write(a, _) | MockOp::Read(a, _) => assert_eq!(a % 4, 0),
            }
        }
        let mut out = vec![0u8; 37];
        b.copy_out(off, &mut out);
        assert_eq!(out, data, "offset {off}");
    }
    // the tail word keeps the bytes beyond the data
    m.poke(100, 0xAABB_CCDD);
    b.copy_in(100, &[1, 2]);
    assert_eq!(m.peek(100), 0xAABB_0201);
    let mut w = [0u32; 3];
    b.copy_in_u32(16, &[7, 8, 9]);
    b.copy_out_u32(16, &mut w);
    assert_eq!(w, [7, 8, 9]);
    let mut q = [0u64; 2];
    b.copy_in_u64(32, &[0x1122_3344_5566_7788, 1]);
    b.copy_out_u64(32, &mut q);
    assert_eq!(q, [0x1122_3344_5566_7788, 1]);
    assert_eq!(b.read_u64(32), 0x1122_3344_5566_7788);
}

#[test]
#[should_panic(expected = "not 4-byte aligned")]
fn dma_unaligned_offset_panics() {
    let b = DmaBuf::new(MockRegs::new(64), 0);
    b.copy_in(2, &[1]);
}

/// A small axi_dmac model: 4 IDs, the queue takes one submission at a time
/// (SUBMIT reads 1 while 4 transfers are outstanding), TRANSFER_DONE bit
/// set by `complete`.
fn dmac_model() -> Arc<MockRegs> {
    let outstanding = std::sync::Mutex::new(Vec::<u32>::new());
    Arc::new(MockRegs::with_hook(0x1000, move |w, op| {
        let mut q = outstanding.lock().unwrap();
        match op {
            MockOp::Write(dr::TRANSFER_SUBMIT, 1) => {
                let id = w[dr::TRANSFER_ID / 4];
                w[dr::TRANSFER_DONE / 4] &= !(1 << id);
                q.push(id);
                w[dr::TRANSFER_ID / 4] = (id + 1) % 4;
                w[dr::TRANSFER_SUBMIT / 4] = (q.len() >= 4) as u32;
            }
            MockOp::Write(dr::CONTROL, 0) => {
                q.clear();
                w[dr::TRANSFER_ID / 4] = 0;
                w[dr::TRANSFER_SUBMIT / 4] = 0;
            }
            // test hook: writing STATUS completes the oldest transfer
            MockOp::Write(dr::STATUS, _) => {
                if !q.is_empty() {
                    let id = q.remove(0);
                    w[dr::TRANSFER_DONE / 4] |= 1 << id;
                    w[dr::TRANSFER_SUBMIT / 4] = 0;
                }
            }
            _ => {}
        }
    }))
}

#[test]
fn dmac_stream_to_mem_always_sets_tlast() {
    let m = dmac_model();
    m.poke(dr::IDENTIFICATION, dr::IDENT);
    let d = AxiDmac::probe(m.clone()).unwrap();
    d.start();
    m.clear_log();
    let id = d.submit_to_mem(0x3ef0_2000, 8192).unwrap().unwrap();
    assert_eq!(id, TransferId(0));
    assert_eq!(
        m.writes(),
        vec![
            (dr::FLAGS, dr::FLAGS_TLAST),
            (dr::DEST_ADDRESS, 0x3ef0_2000),
            (dr::X_LENGTH, 8191),
            (dr::Y_LENGTH, 0),
            (dr::TRANSFER_SUBMIT, 1)
        ]
    );
    assert!(!d.is_done(id));
    m.write32(dr::STATUS, 0);
    assert!(d.is_done(id));
    assert!(d.submit_to_mem(0, 12).is_err());
}

#[test]
fn rx_ring_in_order_and_queue_full() {
    let m = dmac_model();
    let buf = Arc::new(MockRegs::new(8 * 64));
    let mut r = RxRing::new(AxiDmac::new(m.clone()), DmaBuf::new(buf.clone(), 0x1000), 64, 8).unwrap();
    r.start().unwrap();
    assert_eq!(r.queued(), 4);
    assert_eq!(r.poll(), None);
    let mut seen = vec![];
    for k in 0..10 {
        // the "device" writes slot data, then completes the transfer
        let slot = seen.len() % 8;
        buf.poke(slot * 64, 100 + k);
        m.write32(dr::STATUS, 0);
        let off = r.poll().expect("done");
        seen.push(off);
        assert_eq!(r.buf.read_u32(off), 100 + k);
        r.release().unwrap();
        assert_eq!(r.queued(), 4);
    }
    assert_eq!(seen, vec![0, 64, 128, 192, 256, 320, 384, 448, 0, 64]);
    // destination addresses rotate over the slots
    let dests: Vec<u32> = m.writes().into_iter().filter(|(a, _)| *a == dr::DEST_ADDRESS).map(|(_, v)| v).collect();
    assert_eq!(&dests[..9], &[0x1000, 0x1040, 0x1080, 0x10c0, 0x1100, 0x1140, 0x1180, 0x11c0, 0x1000]);
}

#[test]
fn tx_ring_waits_while_full() {
    let m = dmac_model();
    let buf = Arc::new(MockRegs::new(16 * 64));
    let mut t = TxRing::new(AxiDmac::new(m.clone()), DmaBuf::new(buf.clone(), 0x2000), 64, 16).unwrap();
    t.start();
    for k in 0..4u8 {
        assert!(t.send(&[k; 16], || panic!("not full yet")).unwrap());
    }
    let mut waits = 0;
    let mm = m.clone();
    assert!(t
        .send(&[9; 16], || {
            waits += 1;
            mm.write32(dr::STATUS, 0);
            true
        })
        .unwrap());
    assert_eq!(waits, 1);
    assert_eq!(buf.peek(4 * 64), 0x0909_0909);
    let srcs: Vec<u32> = m.writes().into_iter().filter(|(a, _)| *a == dr::SRC_ADDRESS).map(|(_, v)| v).collect();
    assert_eq!(&srcs[..5], &[0x2000, 0x2040, 0x2080, 0x20c0, 0x2100]);
    let flags: Vec<u32> = m.writes().into_iter().filter(|(a, _)| *a == dr::FLAGS).map(|(_, v)| v).collect();
    assert!(flags.iter().all(|f| *f == dr::FLAGS_TLAST));
}

#[test]
fn regio_typed_helpers() {
    use regs::dvbs2_rx as rx;
    use regs::dvbs2_rx::slot as sl;
    let m = MockRegs::new(rx::CORE.size);
    m.wr_at(sl::ARRAY, 1, sl::DDC_CFG, sl::ddc_cfg::DECIM.val(6) | sl::ddc_cfg::TAPS.val(72) | sl::ddc_cfg::SHIFT.val(12));
    assert_eq!(m.peek(0x124), 6 | 72 << 8 | 12 << 24);
    assert_eq!(m.rd_at(sl::ARRAY, 1, sl::DDC_CFG), 6 | 72 << 8 | 12 << 24);
    m.modify(rx::CTRL, |v| rx::ctrl::SLOT_EN.set(v, 2));
    assert_eq!(m.peek(0x210), 2 << 8);
}

#[test]
fn iio_attributes_and_debugfs() {
    let t = tmpdir("iio");
    let root = SysRoot { sys: t.0.join("sys"), dev: t.0.join("dev"), debugfs: t.0.join("debug") };
    let phy = root.sys.join("bus/iio/devices/iio:device0");
    let dds = root.sys.join("bus/iio/devices/iio:device3");
    w(&phy.join("name"), "ad9361-phy\n");
    w(&dds.join("name"), "cf-ad9361-dds-core-lpc\n");
    w(&root.sys.join("bus/iio/devices/iio:device1/name"), "xadc\n");
    w(&phy.join("in_voltage_sampling_frequency"), "12000000\n");
    w(&phy.join("in_voltage0_hardwaregain"), "71.000000 dB\n");
    w(&phy.join("out_voltage0_hardwaregain"), "-10.000000 dB\n");
    w(&root.debugfs.join("iio/iio:device0/loopback"), "0\n");
    w(&root.debugfs.join("iio/iio:device3/direct_reg_access"), "0x0\n");
    let a = Ad9361::open_in(&root).unwrap();
    assert_eq!(a.phy.index, 0);
    assert_eq!(a.rx_sample_rate().unwrap(), 12e6);
    assert_eq!(a.rx_gain(0).unwrap(), 71.0);
    assert_eq!(a.tx_attenuation(0).unwrap(), 10.0);
    a.set_tx_attenuation(0, 40.0).unwrap();
    assert_eq!(std::fs::read_to_string(phy.join("out_voltage0_hardwaregain")).unwrap(), "-40.00");
    a.set_rx_sample_rate(2_000_000.4).unwrap();
    assert_eq!(std::fs::read_to_string(phy.join("in_voltage_sampling_frequency")).unwrap(), "2000000");
    a.set_gain_mode(0, GainMode::SlowAttack).unwrap();
    assert_eq!(std::fs::read_to_string(phy.join("in_voltage0_gain_control_mode")).unwrap(), "slow_attack");
    a.set_bist_loopback(1).unwrap();
    assert_eq!(a.bist_loopback().unwrap(), 1);
    a.set_dac_source(1, DacSource::Dma).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.debugfs.join("iio/iio:device3/direct_reg_access")).unwrap(),
        "0x458 0x2"
    );
    assert!(a.set_tx_attenuation(0, -1.0).is_err());
}
