//! Tests that run the generated harness in a simulator.
//!
//! Passing the analyzer checks only the shape, and running on a board needs
//! the board. Simulation lets `cargo test` catch behaviour bugs, such as one
//! write sending many beats.
//!
//! The tests run `sim`, the top without the transport and the clock
//! generation. `top` has the MMCM and the JTAG bridge primitives, which are
//! Vivado blackboxes. Everything from the AXI4-Lite window down comes from the
//! same `core_body`, so what passes here is the same logic as on the board.

use std::fs;
use std::path::Path;
use std::process::Command;

use clap::Parser;

/// The fixture's Veryl.toml. It needs the `hns` package, because the output
/// refers to `hns::axil`, `hns::fifo` and `hns::mem`.
fn veryl_toml() -> String {
    format!(
        "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n\n[dependencies]\nhns = {{ path = \"{}/rtl/hns\" }}\n\n[lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// Runs `veryl test` as a library.
///
/// This does not call the `veryl` on `PATH`, so the test cannot pick up a
/// version different from the linked analyzer.
fn veryl_test(dir: &Path) -> bool {
    #[derive(Parser)]
    struct Args {
        #[command(flatten)]
        opt: veryl::OptTest,
    }

    let args = Args::parse_from(["test"]);
    let mut metadata = veryl_metadata::Metadata::load(dir.join("Veryl.toml")).unwrap();
    veryl::cmd_test::CmdTest::new(args.opt)
        .exec(&mut metadata)
        .expect("the simulator must run")
}

fn fixture(harness_toml: &str, dut: &str, tb: &str) -> tempfile::TempDir {
    fixture_with(&veryl_toml(), harness_toml, dut, tb)
}

/// `fixture` with a Veryl.toml of its own, for a DUT that has dependencies.
fn fixture_with(veryl_toml: &str, harness_toml: &str, dut: &str, tb: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src").join("dut_top.veryl"), dut).unwrap();

    gen_for_sim(dir.path());

    // The test bench is not generated, so it is written after gen. If `tb` is
    // empty, the caller writes it later, after reading the map offsets.
    //
    // It goes into the generated project, where `sim` is. The DUT project
    // cannot see `sim`.
    if !tb.is_empty() {
        write_tb(dir.path(), tb);
    }
    dir
}

fn gen_for_sim(root: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "digilent/arty-a7-35"])
        .current_dir(root)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "gen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Writes a test bench into the generated project.
fn write_tb(root: &Path, tb: impl AsRef<str>) {
    fs::write(root.join("hns").join("src").join("tb.veryl"), tb.as_ref()).unwrap();
}

/// Procedures that access the AXI4-Lite window, shared by every test bench.
const BUS: &str = r#"
    inst clk: $tb::clock_gen;
    inst rst: $tb::reset_gen(clk);

    var awaddr : logic<32>;
    var awvalid: logic    ;
    var awready: logic    ;
    var wdata  : logic<32>;
    var wstrb  : logic<4> ;
    var wvalid : logic    ;
    var wready : logic    ;
    var bresp  : logic<2> ;
    var bvalid : logic    ;
    var bready : logic    ;
    var araddr : logic<32>;
    var arvalid: logic    ;
    var arready: logic    ;
    var rdata  : logic<32>;
    var rresp  : logic<2> ;
    var rvalid : logic    ;
    var rready : logic    ;

    inst u: sim (
        i_clk    : clk    ,
        i_rst    : rst    ,
        i_awaddr : awaddr ,
        i_awvalid: awvalid,
        o_awready: awready,
        i_wdata  : wdata  ,
        i_wstrb  : wstrb  ,
        i_wvalid : wvalid ,
        o_wready : wready ,
        o_bresp  : bresp  ,
        o_bvalid : bvalid ,
        i_bready : bready ,
        i_araddr : araddr ,
        i_arvalid: arvalid,
        o_arready: arready,
        o_rdata  : rdata  ,
        o_rresp  : rresp  ,
        o_rvalid : rvalid ,
        i_rready : rready ,
    );

    // Wait for the response; do not count a fixed number of cycles. Registers
    // and BRAM regions answer in one cycle, but `dram` goes through AXI4 and
    // arbitration and takes longer. A fixed count returns the value of the
    // previous read, which looks plausible.
    function wr (
        addr: input logic<32>,
        data: input logic<32>,
    ) {
        awaddr  = addr;
        wdata   = data;
        wstrb   = 4'hf;
        awvalid = 1;
        wvalid  = 1;
        for _i in 0..64 {
            if awready {
                break;
            }
            clk.next(1);
        }
        clk.next(1);
        awvalid = 0;
        wvalid  = 0;
        for _i in 0..64 {
            if bvalid {
                break;
            }
            clk.next(1);
        }
        clk.next(1);
    }

    function rd (
        addr: input logic<32>,
    ) -> logic<32> {
        araddr  = addr;
        arvalid = 1;
        for _i in 0..64 {
            if arready {
                break;
            }
            clk.next(1);
        }
        clk.next(1);
        arvalid = 0;
        for _i in 0..64 {
            if rvalid {
                break;
            }
            clk.next(1);
        }
        return rdata;
    }

    function start () {
        awvalid = 0;
        wvalid  = 0;
        arvalid = 0;
        bready  = 1;
        rready  = 1;
        wstrb   = 4'hf;
        rst.assert(4);
        clk.next(4);
    }
"#;

/// A DUT with an output stream. It counts only when `i_run && i_ready`, so the
/// FIFO always holds 0, 1, 2, ... in order, and the expected values are known.
const STREAM_DUT: &str = r#"
module dut_top (
    i_clk  : input  clock   ,
    i_rst  : input  reset   ,
    i_run  : input  logic   ,
    o_valid: output logic   ,
    o_data : output logic<8>,
    i_ready: input  logic   ,
) {
    var count: logic<8>;
    always_ff {
        if_reset {
            count = 0;
        } else if i_run && i_ready {
            count = count + 1;
        }
    }
    assign o_valid = i_run;
    assign o_data  = count;
}
"#;

const STREAM_MANIFEST: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.tx]\ncontract = \"valid_ready\"\nbacking = \"host_poll_fifo\"\ndepth = 16\nports = { valid = \"o_valid\", ready = \"i_ready\", data = \"o_data\" }\n";

/// The `host_poll_fifo` rules hold in simulation.
#[test]
fn a_host_poll_fifo_pops_one_entry_per_write() {
    let dir = fixture(STREAM_MANIFEST, STREAM_DUT, "");
    let map = offsets(dir.path());
    let (magic, run, data, level, depth, pop) = (
        offset_of(&map, "harness_magic"),
        offset_of(&map, "i_run"),
        offset_of(&map, "tx_data"),
        offset_of(&map, "tx_level"),
        offset_of(&map, "tx_depth"),
        offset_of(&map, "tx_pop"),
    );
    let tb = format!(
        r#"
#[test(host_poll_fifo_window)]
module host_poll_fifo_window {{
{BUS}
    initial {{
        start();

        // Identity header.
        $assert(rd({magic}) == 32'h5648524e);

        // The depth is 16 as in the manifest. The host can read it, so it can
        // also tell whether the default was used.
        $assert(rd({depth}) == 16);
        $assert(rd({level}) == 0);

        // Run the DUT. When the FIFO is full, ready goes low and the DUT stops.
        wr({run}, 1);
        clk.next(40);
        $assert(rd({level}) == 16);

        // A read does not pop. Two reads give the same entry.
        $assert(rd({data}) == 0);
        $assert(rd({data}) == 0);
        $assert(rd({level}) == 16);

        // One pop write advances one entry. The order is 0, 1, 2, ...
        wr({pop}, 1);
        $assert(rd({data}) == 1);
        wr({pop}, 1);
        $assert(rd({data}) == 2);

        // Stop the DUT and drain: the level falls to 0.
        wr({run}, 0);
        clk.next(4);
        for i in 0..16 {{
            wr({pop}, 1);
        }}
        $assert(rd({level}) == 0);

        // An access outside the window returns SLVERR, not silence.
        var out_of_window: logic<32>;
        out_of_window = rd(32'h100);
        $assert(rresp == 2'b10);

        $finish();
    }}
}}
"#
    );

    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `valid_only` counts what it drops.
///
/// The DUT has no `i_ready`, so it pushes every cycle. The 16-entry FIFO fills
/// quickly, and after that the drop counter increases.
#[test]
fn a_valid_only_stream_counts_what_it_drops() {
    let dut = r#"
module dut_top (
    i_clk  : input  clock   ,
    i_rst  : input  reset   ,
    i_run  : input  logic   ,
    o_valid: output logic   ,
    o_data : output logic<8>,
) {
    var count: logic<8>;
    always_ff {
        if_reset {
            count = 0;
        } else if i_run {
            count = count + 1;
        }
    }
    assign o_valid = i_run;
    assign o_data  = count;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.tx]\ncontract = \"valid_only\"\nbacking = \"host_poll_fifo\"\ndepth = 16\nports = { valid = \"o_valid\", data = \"o_data\" }\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (run, data, level, drops, pop) = (
        offset_of(&map, "i_run"),
        offset_of(&map, "tx_data"),
        offset_of(&map, "tx_level"),
        offset_of(&map, "tx_drops"),
        offset_of(&map, "tx_pop"),
    );
    let tb = format!(
        r#"
#[test(valid_only_drops)]
module valid_only_drops {{
{BUS}
    initial {{
        start();

        // Nothing is dropped before the run.
        $assert(rd({drops}) == 0);

        // Push for 32 cycles into 16 entries. The DUT cannot be stopped, so it overflows.
        wr({run}, 1);
        clk.next(32);
        wr({run}, 0);
        clk.next(4);

        $assert(rd({level}) == 16);
        $assert(rd({drops}) >: 0);

        // The order is kept after overflow: new entries are dropped, and
        // entries already stored are not pushed out.
        $assert(rd({data}) == 0);
        wr({pop}, 1);
        $assert(rd({data}) == 1);

        $finish();
    }}
}}
"#
    );

    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A core that retires exactly 20 instructions, one every other cycle,
/// with RVFI-style ports, for the `trace` tests.
const TRACE_DUT: &str = r#"
module dut_top (
    i_clk          : input  clock    ,
    i_rst          : input  reset    ,
    i_go           : input  logic    ,
    o_rvfi_valid   : output logic    ,
    o_rvfi_pc_rdata: output logic<32>,
    o_rvfi_insn    : output logic<32>,
    o_rvfi_rd_addr : output logic<5> ,
    o_rvfi_rd_wdata: output logic<32>,
) {
    var phase: logic    ;
    var pc   : logic<32>;
    var n    : logic<5> ;
    // Exactly 20 instructions, one every other cycle, however long `go` is
    // high.
    let active: logic = i_go & (n != 20);
    always_ff {
        if_reset {
            phase = 0;
            pc    = 0;
            n     = 0;
        } else if active {
            phase = ~phase;
            if phase {
                pc = pc + 4;
                n  = n + 1;
            }
        }
    }
    assign o_rvfi_valid    = active & phase;
    assign o_rvfi_pc_rdata = pc;
    assign o_rvfi_insn     = 32'h0000_0013;
    assign o_rvfi_rd_addr  = 5'd10;
    assign o_rvfi_rd_wdata = ~pc;
}
"#;

/// `trace`: the ring keeps the last records, each with its cycle count, and
/// the window reads them, the words above the record as 0.
#[test]
fn a_trace_ring_keeps_the_last_records() {
    let dut = TRACE_DUT;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.go]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_go\"]\n\n[bundle.rvfi]\nbacking = \"trace\"\nformat = \"rvfi\"\ndepth = 8\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    // cycle, pc_rdata, insn, rd_addr, rd_wdata: 133 bits, 5 words, padded to 8.
    assert_eq!(map["traces"][0]["record_bits"], 133);
    let entry = 32;
    let (go, run, count, wrapped, base) = (
        offset_of(&map, "i_go"),
        offset_of(&map, "rvfi_run"),
        offset_of(&map, "rvfi_count"),
        offset_of(&map, "rvfi_wrapped"),
        region_base(&map, "rvfi"),
    );
    let at = |index: u64, word: u64| base + index * entry + 4 * word;
    let (e3, e4, e4c, e5c, e4rd, e4pad) =
        (at(3, 1), at(4, 1), at(4, 0), at(5, 0), at(4, 4), at(4, 7));
    let tb = format!(
        r#"
#[test(trace_ring)]
module trace_ring {{
{BUS}
    initial {{
        start();

        $assert(rd({count}) == 0);

        // 20 instructions into 8 entries.
        wr({run}, 1);
        wr({go}, 1);
        clk.next(60);
        wr({run}, 0);
        $assert(rd({count}) == 20);
        $assert(rd({wrapped}) == 1);

        // The oldest is entry 20 % 8 = 4. Entries 4 and 3 are the oldest and
        // the newest records.
        $assert(rd({e4}) + 28 == rd({e3}));
        // One instruction every other cycle.
        $assert(rd({e5c}) - rd({e4c}) == 2);
        // rd_wdata starts at bit 101: 27 bits of it in word 3, the rest in 4.
        $assert(rd({e4rd}) == (~rd({e4}) >> 27) & 32'h1f);
        $assert(rd({e4pad}) == 0);

        // A write is dropped, and the window does not hang on it.
        wr({e4}, 32'hdead_beef);
        $assert(rd({e4}) != 32'hdead_beef);

        // A new run starts over.
        wr({run}, 1);
        $assert(rd({count}) == 0);
        $assert(rd({wrapped}) == 0);
        $finish();
    }}
}}
"#
    );

    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `trace` with a trigger: armed on a pc, it keeps two records after it and
/// freezes, whatever comes later.
#[test]
fn a_trace_trigger_freezes_the_ring_after_it() {
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.go]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_go\"]\n\n[bundle.rvfi]\nbacking = \"trace\"\nformat = \"rvfi\"\ndepth = 8\ntrigger = [\"o_rvfi_pc_rdata\"]\n";

    let dir = fixture(manifest, TRACE_DUT, "");
    let map = offsets(dir.path());
    let entry = 32;
    let (go, run, count, arm, after, tmask, tvalue, hit, hit_at, base) = (
        offset_of(&map, "i_go"),
        offset_of(&map, "rvfi_run"),
        offset_of(&map, "rvfi_count"),
        offset_of(&map, "rvfi_arm"),
        offset_of(&map, "rvfi_after"),
        offset_of(&map, "rvfi_tmask"),
        offset_of(&map, "rvfi_tvalue"),
        offset_of(&map, "rvfi_hit"),
        offset_of(&map, "rvfi_hit_at"),
        region_base(&map, "rvfi"),
    );
    // pc_rdata is the first word of the mask; its "not 0" bit, in the
    // second, stays off.
    let at = |index: u64| base + index * entry + 4;
    let (e2, e4) = (at(2), at(4));
    let tb = format!(
        r#"
#[test(trace_trigger)]
module trace_trigger {{
{BUS}
    initial {{
        start();

        // pc 40 is the 11th instruction (record 10); keep 2 after it.
        wr({tmask}, 32'hffff_ffff);
        wr({tvalue}, 40);
        wr({after}, 2);
        wr({arm}, 1);
        wr({run}, 1);
        wr({go}, 1);
        clk.next(60);

        $assert(rd({hit}) == 1);
        $assert(rd({hit_at}) == 10);
        // Frozen at 13 records, though the core ran 20.
        $assert(rd({count}) == 13);
        $assert(rd({e2}) == 40);
        $assert(rd({e4}) == 48);
        $finish();
    }}
}}
"#
    );

    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `pc_rdata!=0`: the field's "not 0" bit, above the fields in the trigger
/// data. The first record has pc 0, so the trigger is the second.
#[test]
fn a_trace_trigger_tests_that_a_field_is_not_0() {
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.go]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_go\"]\n\n[bundle.rvfi]\nbacking = \"trace\"\nformat = \"rvfi\"\ndepth = 8\ntrigger = [\"o_rvfi_pc_rdata\"]\n";

    let dir = fixture(manifest, TRACE_DUT, "");
    let map = offsets(dir.path());
    let nonzero = map["traces"][0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "pc_rdata")
        .unwrap()["nonzero_lsb"]
        .as_u64()
        .unwrap();
    assert_eq!(nonzero, 32);
    let (go, run, count, arm, tmask, tvalue, hit, hit_at) = (
        offset_of(&map, "i_go"),
        offset_of(&map, "rvfi_run"),
        offset_of(&map, "rvfi_count"),
        offset_of(&map, "rvfi_arm"),
        offset_of(&map, "rvfi_tmask"),
        offset_of(&map, "rvfi_tvalue"),
        offset_of(&map, "rvfi_hit"),
        offset_of(&map, "rvfi_hit_at"),
    );
    // Bit 32 is bit 0 of the second word.
    let (tmask1, tvalue1) = (tmask + 4, tvalue + 4);
    let tb = format!(
        r#"
#[test(trace_trigger_not_0)]
module trace_trigger_not_0 {{
{BUS}
    initial {{
        start();

        wr({tmask1}, 1);
        wr({tvalue1}, 1);
        wr({arm}, 1);
        wr({run}, 1);
        wr({go}, 1);
        clk.next(60);

        $assert(rd({hit}) == 1);
        $assert(rd({hit_at}) == 1);
        $assert(rd({count}) == 2);
        $finish();
    }}
}}
"#
    );

    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// Reads offsets from `regs.json`, so test benches do not hard-code addresses.
fn offsets(dir: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(dir.join("hns/regs.json")).unwrap()).unwrap()
}

fn region_base(map: &serde_json::Value, name: &str) -> u64 {
    map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|region| region["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not a region"))["window_base"]
        .as_u64()
        .unwrap()
}

fn offset_of(map: &serde_json::Value, name: &str) -> u64 {
    map["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|register| register["name"] == name)
        .unwrap_or_else(|| panic!("{name} is missing from the map"))["offset"]
        .as_u64()
        .unwrap()
}

/// `bram_preload`: the host loads it, and the DUT reads it.
#[test]
fn a_preloaded_memory_is_read_by_the_dut() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_run       : input  logic    ,
    o_imem_addr : output logic<8> ,
    i_imem_rdata: input  logic<32>,
    o_last      : output logic<32>,
) {
    var addr: logic<8>;
    always_ff {
        if_reset {
            addr   = 0;
            o_last = 0;
        } else if i_run {
            addr   = addr + 1;
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = addr;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"word\"\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (run, last, maddr, mdata, depth) = (
        offset_of(&map, "i_run"),
        offset_of(&map, "o_last"),
        offset_of(&map, "imem_maddr"),
        offset_of(&map, "imem_mdata"),
        offset_of(&map, "imem_depth"),
    );

    let tb = format!(
        r#"
#[test(preloaded_memory)]
module preloaded_memory {{
{BUS}
    initial {{
        start();

        // The depth comes from the address width (2^8), and it can be read.
        $assert(rd({depth}) == 256);

        // Not running yet.
        $assert(rd({last}) == 0);

        // Load. The address advances on each write, so one word takes one
        // transaction.
        wr({maddr}, 0);
        for i in 0..8 {{
            wr({mdata}, 32'ha5a5_0000);
        }}
        // It advanced by the 8 writes.
        $assert(rd({maddr}) == 8);

        // Read back does not advance. Set the address, then read.
        wr({maddr}, 3);
        $assert(rd({mdata}) == 32'ha5a5_0000);
        $assert(rd({maddr}) == 3);

        // Let the DUT read. Stop before it leaves the loaded range.
        wr({run}, 1);
        clk.next(4);
        wr({run}, 0);
        $assert(rd({last}) == 32'ha5a5_0000);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// Loads entries wider than 32 bits through the window.
///
/// The window is 32 bits, so a 64-bit entry takes two writes. The entry is
/// committed when the top word is written, and only then the address advances
/// by one. It must not advance on each word.
#[test]
fn a_memory_wider_than_the_window_commits_one_entry_at_a_time() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_run       : input  logic    ,
    o_imem_addr : output logic<8> ,
    i_imem_rdata: input  logic<64>,
    o_last      : output logic<64>,
) {
    var addr: logic<8>;
    always_ff {
        if_reset {
            addr   = 0;
            o_last = 0;
        } else if i_run {
            addr   = addr + 1;
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = addr;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"word\"\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (run, last, maddr, mdata) = (
        offset_of(&map, "i_run"),
        offset_of(&map, "o_last"),
        offset_of(&map, "imem_maddr"),
        offset_of(&map, "imem_mdata"),
    );
    // A 64-bit entry takes two words.
    let mdata_hi = mdata + 4;
    let last_hi = last + 4;

    let tb = format!(
        r#"
#[test(wide_memory_window)]
module wide_memory_window {{
{BUS}
    initial {{
        start();

        // First entry: low word, then high word. Writing the high word commits it.
        wr({maddr}, 0);
        wr({mdata}, 32'h1111_2222);
        $assert(rd({maddr}) == 0);          // not advanced yet
        wr({mdata_hi}, 32'h3333_4444);
        $assert(rd({maddr}) == 1);          // advanced by one entry

        // Second entry.
        wr({mdata}, 32'haaaa_bbbb);
        wr({mdata_hi}, 32'hcccc_dddd);
        $assert(rd({maddr}) == 2);

        // Read back. Address 0 has the first entry, address 1 the second.
        wr({maddr}, 0);
        $assert(rd({mdata}) == 32'h1111_2222);
        $assert(rd({mdata_hi}) == 32'h3333_4444);
        wr({maddr}, 1);
        $assert(rd({mdata}) == 32'haaaa_bbbb);
        $assert(rd({mdata_hi}) == 32'hcccc_dddd);
        $assert(rd({maddr}) == 1);          // a read does not advance

        // Let the DUT read. The address advances while it runs (the `i_run`
        // write itself takes a few cycles), so fill the range with one value.
        wr({maddr}, 0);
        for i in 0..16 {{
            wr({mdata}, 32'h1111_2222);
            wr({mdata_hi}, 32'h3333_4444);
        }}
        wr({run}, 1);
        clk.next(2);
        wr({run}, 0);
        $assert(rd({last}) == 32'h1111_2222);
        $assert(rd({last_hi}) == 32'h3333_4444);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `bram`: the host reads what the DUT wrote (the memory is dual-port).
#[test]
fn a_memory_the_dut_writes_is_read_back_by_the_host() {
    let dut = r#"
module dut_top (
    i_clk      : input  clock    ,
    i_rst      : input  reset    ,
    i_run      : input  logic    ,
    o_ram_addr : output logic<8> ,
    i_ram_rdata: input  logic<32>,
    o_ram_wdata: output logic<32>,
    o_ram_we   : output logic    ,
    o_seen     : output logic<32>,
) {
    var addr: logic<8>;
    always_ff {
        if_reset {
            addr   = 0;
            o_seen = 0;
        } else if i_run {
            addr   = addr + 1;
            o_seen = i_ram_rdata;
        }
    }
    assign o_ram_addr  = addr;
    assign o_ram_wdata = {{24'b0, addr}};
    assign o_ram_we    = i_run;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.seen]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_seen\"]\n\n[bundle.ram]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram\"\naddressing = \"word\"\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (run, maddr, mdata) = (
        offset_of(&map, "i_run"),
        offset_of(&map, "ram_maddr"),
        offset_of(&map, "ram_mdata"),
    );

    let tb = format!(
        r#"
#[test(dut_writes_memory)]
module dut_writes_memory {{
{BUS}
    initial {{
        start();

        // Let the DUT write a little. Address k gets k.
        wr({run}, 1);
        clk.next(8);
        wr({run}, 0);
        clk.next(2);

        // Read back from the host, on the other port of the same memory.
        wr({maddr}, 2);
        $assert(rd({mdata}) == 2);
        wr({maddr}, 5);
        $assert(rd({mdata}) == 5);

        // A host write can be read back at the same address.
        wr({maddr}, 100);
        wr({mdata}, 32'h1234);
        wr({maddr}, 100);
        $assert(rd({mdata}) == 32'h1234);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// Byte addresses and out-of-range accesses.
///
/// The DUT gives byte addresses, and an entry is 32 bits (4 bytes), so 4
/// addresses make one entry. Beyond the depth, the read returns 0 and `oor`
/// counts it. The address must not wrap around to another entry.
#[test]
fn a_byte_addressed_memory_counts_what_falls_outside() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_addr      : input  logic<16>,
    o_imem_addr : output logic<16>,
    i_imem_rdata: input  logic<32>,
    o_last      : output logic<32>,
) {
    always_ff {
        if_reset {
            o_last = 0;
        } else {
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = i_addr;
}
"#;
    // The host sets the DUT address directly, so it can make an out-of-range access.
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.addr]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_addr\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"byte\"\ndepth = 16\nports = { addr = \"o_imem_addr\", rdata = \"i_imem_rdata\" }\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (addr, last, maddr, mdata, oor) = (
        offset_of(&map, "i_addr"),
        offset_of(&map, "o_last"),
        offset_of(&map, "imem_maddr"),
        offset_of(&map, "imem_mdata"),
        offset_of(&map, "imem_oor"),
    );

    let tb = format!(
        r#"
#[test(byte_addressed_memory)]
module byte_addressed_memory {{
{BUS}
    initial {{
        start();

        // Load 16 entries. Entry k gets k.
        wr({maddr}, 0);
        for i in 0..16 {{
            wr({mdata}, i);
        }}

        // 4 bytes per entry. Address 8 is entry 2.
        wr({addr}, 8);
        clk.next(4);
        $assert(rd({last}) == 2);

        // An offset inside an entry does not change the entry.
        wr({addr}, 11);
        clk.next(4);
        $assert(rd({last}) == 2);

        wr({addr}, 12);
        clk.next(4);
        $assert(rd({last}) == 3);

        // No out-of-range access so far.
        $assert(rd({oor}) == 0);

        // 16 entries = 64 bytes. Address 64 is out of range and must not wrap to entry 0.
        wr({addr}, 64);
        clk.next(4);
        $assert(rd({last}) == 0);
        $assert(rd({oor}) >: 0);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `dut_base` lets the DUT use its own addresses: the harness subtracts the
/// base, and an address below it is out of range, like one past the end.
#[test]
fn a_memory_with_a_dut_base_answers_from_its_base_up() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_addr      : input  logic<16>,
    o_imem_addr : output logic<16>,
    i_imem_rdata: input  logic<32>,
    o_last      : output logic<32>,
) {
    always_ff {
        if_reset {
            o_last = 0;
        } else {
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = i_addr;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.addr]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_addr\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"byte\"\ndepth = 16\ndut_base = 0x8000\nports = { addr = \"o_imem_addr\", rdata = \"i_imem_rdata\" }\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    // The host learns the base from the map.
    assert_eq!(map["dut_base"]["imem"], 0x8000, "{map:#}");
    // A preload memory is not where the program's stores show.
    assert_eq!(map["dut_read_only"][0], "imem", "{map:#}");
    let (addr, last, maddr, mdata, oor) = (
        offset_of(&map, "i_addr"),
        offset_of(&map, "o_last"),
        offset_of(&map, "imem_maddr"),
        offset_of(&map, "imem_mdata"),
        offset_of(&map, "imem_oor"),
    );

    let tb = format!(
        r#"
#[test(memory_with_a_dut_base)]
module memory_with_a_dut_base {{
{BUS}
    var counted: logic<32>;

    initial {{
        start();

        // Entry k gets k + 1, so entry 0 is not 0.
        wr({maddr}, 0);
        for i in 0..16 {{
            wr({mdata}, i + 1);
        }}

        // The base is entry 0. Until now the DUT drove address 0, which is
        // below the base, so the counter has already counted those cycles.
        wr({addr}, 32'h8000);
        clk.next(4);
        $assert(rd({last}) == 1);
        counted = rd({oor});

        wr({addr}, 32'h8008);
        clk.next(4);
        $assert(rd({last}) == 3);
        $assert(rd({oor}) == counted);

        // Just below the base: out of range, not the top of the memory.
        wr({addr}, 32'h7ffc);
        clk.next(4);
        $assert(rd({last}) == 0);
        $assert(rd({oor}) >: counted);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// Writes are whole lines, and reads are words.
///
/// A cache drain writes a 64-byte line at once, and later loads read it as 8
/// beats of 64 bits. One entry is one line, and a read selects the word in the
/// entry by the middle address bits. Bytes not enabled by the byte strobe do
/// not change.
#[test]
fn a_line_write_and_word_reads_share_one_memory() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock     ,
    i_rst       : input  reset     ,
    i_addr      : input  logic<16> ,
    i_wen       : input  logic     ,
    i_wdata     : input  logic<128>,
    i_wstrb     : input  logic<16> ,
    o_dmem_addr : output logic<16> ,
    i_dmem_rdata: input  logic<32> ,
    o_dmem_wdata: output logic<128>,
    o_dmem_wstrb: output logic<16> ,
    o_dmem_wen  : output logic     ,
    o_last      : output logic<32> ,
) {
    always_ff {
        if_reset {
            o_last = 0;
        } else {
            o_last = i_dmem_rdata;
        }
    }
    assign o_dmem_addr  = i_addr;
    assign o_dmem_wdata = i_wdata;
    assign o_dmem_wstrb = i_wstrb;
    assign o_dmem_wen   = i_wen;
}
"#;
    // Entry = 128 bits (16 bytes), read = 32 bits. Four words per entry.
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.ctl]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_addr\", \"i_wen\", \"i_wdata\", \"i_wstrb\", \"o_last\"]\n\n[bundle.dmem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram\"\naddressing = \"byte\"\ndepth = 16\nports = { addr = \"o_dmem_addr\", rdata = \"i_dmem_rdata\", wdata = \"o_dmem_wdata\", wstrb = \"o_dmem_wstrb\", we = \"o_dmem_wen\" }\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (addr, wen, wdata, wstrb, last) = (
        offset_of(&map, "i_addr"),
        offset_of(&map, "i_wen"),
        offset_of(&map, "i_wdata"),
        offset_of(&map, "i_wstrb"),
        offset_of(&map, "o_last"),
    );

    let tb = format!(
        r#"
#[test(line_write_word_read)]
module line_write_word_read {{
{BUS}
    initial {{
        start();

        // Write one line (4 words = 16 bytes) at once. i_wdata spans 4 window words.
        wr({wdata}, 32'h1111_1111);
        wr({wdata} + 4, 32'h2222_2222);
        wr({wdata} + 8, 32'h3333_3333);
        wr({wdata} + 12, 32'h4444_4444);
        wr({wstrb}, 32'h0000_ffff);   // all 16 bytes enabled
        wr({addr}, 0);
        wr({wen}, 1);
        clk.next(2);
        wr({wen}, 0);

        // Read inside the same entry, selected by the middle address bits.
        wr({addr}, 0);
        clk.next(4);
        $assert(rd({last}) == 32'h1111_1111);
        wr({addr}, 4);
        clk.next(4);
        $assert(rd({last}) == 32'h2222_2222);
        wr({addr}, 12);
        clk.next(4);
        $assert(rd({last}) == 32'h4444_4444);

        // Bytes not enabled by the strobe do not change.
        wr({wdata}, 32'haaaa_aaaa);
        wr({wdata} + 4, 32'hbbbb_bbbb);
        wr({wstrb}, 32'h0000_000f);   // only the first 4 bytes
        wr({addr}, 0);
        wr({wen}, 1);
        clk.next(2);
        wr({wen}, 0);

        wr({addr}, 0);
        clk.next(4);
        $assert(rd({last}) == 32'haaaa_aaaa);   // written
        wr({addr}, 4);
        clk.next(4);
        $assert(rd({last}) == 32'h2222_2222);   // not written, so unchanged

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// Read enable. The memory reads only in cycles where `en` is high, and holds
/// the data otherwise. Out-of-range accesses are counted per access, not per
/// cycle.
#[test]
fn a_read_enable_holds_the_data_and_counts_accesses() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_addr      : input  logic<16>,
    i_en        : input  logic    ,
    o_imem_addr : output logic<16>,
    o_imem_en   : output logic    ,
    i_imem_rdata: input  logic<32>,
    o_last      : output logic<32>,
) {
    always_ff {
        if_reset {
            o_last = 0;
        } else {
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = i_addr;
    assign o_imem_en   = i_en;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.ctl]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_addr\", \"i_en\", \"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"word\"\ndepth = 8\nports = { addr = \"o_imem_addr\", rdata = \"i_imem_rdata\", re = \"o_imem_en\" }\naccess = \"indirect\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (addr, en, last, maddr, mdata, oor) = (
        offset_of(&map, "i_addr"),
        offset_of(&map, "i_en"),
        offset_of(&map, "o_last"),
        offset_of(&map, "imem_maddr"),
        offset_of(&map, "imem_mdata"),
        offset_of(&map, "imem_oor"),
    );

    let tb = format!(
        r#"
#[test(read_enable)]
module read_enable {{
{BUS}
    initial {{
        start();

        wr({maddr}, 0);
        for i in 0..8 {{
            wr({mdata}, 32'hcafe_0000 + i);
        }}

        // Set enable and read entry 1.
        wr({addr}, 1);
        wr({en}, 1);
        clk.next(4);
        $assert(rd({last}) == 32'hcafe_0001);

        // With enable low, the data is held even if the address changes.
        wr({en}, 0);
        wr({addr}, 3);
        clk.next(8);
        $assert(rd({last}) == 32'hcafe_0001);

        // Set enable again, and the new address is read.
        wr({en}, 1);
        clk.next(4);
        $assert(rd({last}) == 32'hcafe_0003);

        // No out-of-range access so far.
        wr({en}, 0);
        $assert(rd({oor}) == 0);

        // Out-of-range is counted only when enable is high.
        wr({addr}, 100);
        clk.next(8);
        $assert(rd({oor}) == 0);      // enable is low, so not counted
        wr({en}, 1);
        clk.next(4);
        wr({en}, 0);
        $assert(rd({oor}) >: 0);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// One write is exactly one beat.
///
/// Without the auto-clear, the DUT keeps capturing from the moment the host
/// writes 1. This was seen on real hardware.
#[test]
fn a_host_driven_valid_sends_exactly_one_beat() {
    let dut = r#"
module dut_top (
    i_clk : input  clock   ,
    i_rst : input  reset   ,
    i_push: input  logic   ,
    i_data: input  logic<8>,
    o_full: output logic   ,
    o_data: output logic<8>,
) {
    var count: logic<4>;
    always_ff {
        if_reset {
            o_data = 0;
            count  = 0;
        } else if i_push {
            o_data = i_data;
            count  = count + 1;
        }
    }
    assign o_full = count == 15;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.push]\ncontract = \"valid_ready\"\nbacking = \"reg\"\nports = { valid = \"i_push\", ready = \"!o_full\", data = \"i_data\" }\n\n[bundle.result]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\nports = [\"o_data\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (magic, push, data, result) = (
        offset_of(&map, "harness_magic"),
        offset_of(&map, "i_push"),
        offset_of(&map, "i_data"),
        offset_of(&map, "o_data"),
    );
    let tb = format!(
        r#"
#[test(one_write_one_beat)]
module one_write_one_beat {{
{BUS}
    initial {{
        start();

        $assert(rd({magic}) == 32'h5648524e);

        // No push yet, so the DUT has captured nothing.
        wr({data}, 32'h5a);
        $assert(rd({result}) == 0);

        // One write sends exactly one beat.
        wr({push}, 1);
        clk.next(4);
        $assert(rd({result}) == 32'h5a);

        // The CSR cleared push itself when the transfer happened. If it stayed
        // 1, one JTAG write would send hundreds of thousands of beats.
        $assert(rd({push}) == 0);

        // Push is low, so writing the next value does not push it.
        wr(12, 32'ha5);
        clk.next(4);
        $assert(rd({result}) == 32'h5a);

        $finish();
    }}
}}
"#
    );

    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// The heartbeat UART puts the right bytes on the wire.
///
/// There is no decoder in the test bench. With start-bit synchronization in
/// the bench, a bench error and an RTL bug look the same. Instead, Rust builds
/// the expected bit sequence and the bench compares it cycle by cycle.
#[test]
fn the_heartbeat_puts_the_identity_line_on_the_wire() {
    // 200 MHz / 25 Mbaud = 8 clocks per bit, to keep the test short.
    const DIV: usize = 8;
    let manifest = format!("{STREAM_MANIFEST}\n[heartbeat]\npin = \"uart_tx\"\nbaud = 25000000\n");
    let dir = fixture(&manifest, STREAM_DUT, "");

    let regs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let magic = regs["magic"].as_u64().unwrap() as u32;
    let hash = regs["map_hash"].as_u64().unwrap() as u32;
    let line = format!("hns {magic:08x} {hash:08x} dut_top\r\n");

    // 8N1: start (0), 8 data bits LSB first, stop (1). The first two bytes
    // cover both the framing and the content.
    let mut bits: Vec<char> = Vec::new();
    for byte in line.bytes().take(2) {
        bits.extend(std::iter::repeat_n('0', DIV));
        for i in 0..8 {
            let bit = if (byte >> i) & 1 == 1 { '1' } else { '0' };
            bits.extend(std::iter::repeat_n(bit, DIV));
        }
        bits.extend(std::iter::repeat_n('1', DIV));
    }

    // Align to the first rising edge, so the test does not depend on how many
    // cycles `start()` takes. The line always starts with 'h' (0x68), whose
    // bits 0..2 are 0, so the first 1 is at cycle 32 of the frame (bit 3).
    let align = DIV * 4;
    assert_eq!(line.as_bytes()[0], b'h');
    let checks: String = bits
        .iter()
        .skip(align)
        .map(|bit| format!("        $assert(tx == 1'b{bit});\n        clk.next(1);\n"))
        .collect();

    let bus = BUS.replace(
        "        i_rready : rready ,\n    );",
        "        i_rready : rready ,\n        o_uart_tx: tx     ,\n    );",
    );
    let tb = format!(
        r#"
#[test(heartbeat)]
module test_heartbeat {{
    var tx: logic;
{bus}
    initial {{
        start();
        // Advance to the first 1 (bit 3 of the leading 'h').
        for i in 0..1000 {{
            if tx == 1'b1 {{
                break;
            }}
            clk.next(1);
        }}
{checks}    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A DMA reads the `host_mem` stand-in through the window.
///
/// The host puts a pattern in the BRAM, runs the DMA, and checks the sum. The
/// sum matters: a beat count alone still matches when the latency is off by one.
#[test]
fn a_dma_reads_the_stand_in_for_host_memory() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_start     : input  logic    ,
    i_addr      : input  logic<64>,
    i_nbytes    : input  logic<32>,
    o_busy      : output logic    ,
    o_sum       : output logic<64>,
    o_beats     : output logic<32>,
    o_errs      : output logic<32>,
    o_cmd_valid : output logic    ,
    i_cmd_ready : input  logic    ,
    o_cmd_addr  : output logic<64>,
    o_cmd_nbytes: output logic<32>,
    i_rd_valid  : input  logic    ,
    o_rd_ready  : output logic    ,
    i_rd_data   : input  logic<64>,
    i_rd_last   : input  logic    ,
    i_rd_error  : input  logic    ,
) {
    const S_IDLE: logic<2> = 2'd0;
    const S_CMD : logic<2> = 2'd1;
    const S_DATA: logic<2> = 2'd2;

    var state: logic<2> ;
    var addr : logic<64>;
    var nb   : logic<32>;
    var sum  : logic<64>;
    var beats: logic<32>;
    var errs : logic<32>;

    always_comb {
        o_cmd_valid  = state == S_CMD;
        o_cmd_addr   = addr;
        o_cmd_nbytes = nb;
        o_rd_ready   = state == S_DATA;
        o_busy       = state != S_IDLE;
        o_sum        = sum;
        o_beats      = beats;
        o_errs       = errs;
    }

    always_ff {
        if_reset {
            state = S_IDLE;
            addr  = 0;
            nb    = 0;
            sum   = 0;
            beats = 0;
            errs  = 0;
        } else {
            case state {
                S_IDLE: {
                    if i_start && i_nbytes != 0 {
                        addr  = i_addr;
                        nb    = i_nbytes;
                        sum   = 0;
                        beats = 0;
                        errs  = 0;
                        state = S_CMD;
                    }
                }
                S_CMD: {
                    if i_cmd_ready {
                        state = S_DATA;
                    }
                }
                S_DATA: {
                    if i_rd_valid {
                        sum   = sum + i_rd_data;
                        beats = beats + 1;
                        if i_rd_error {
                            errs = errs + 1;
                        }
                        if i_rd_last {
                            state = S_IDLE;
                        }
                    }
                }
                default: {
                    state = S_IDLE;
                }
            }
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [bundle.ctl]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\n\
         ports = [\"i_start\", \"i_addr\", \"i_nbytes\", \"o_busy\", \"o_sum\", \"o_beats\", \"o_errs\"]\n\n\
         [bundle.hmem]\nbacking = \"bram\"\ndepth = 8\nstall = true\n\
         ports = { rd_cmd_valid = \"o_cmd_valid\", rd_cmd_ready = \"i_cmd_ready\", \
         rd_cmd_addr = \"o_cmd_addr\", rd_cmd_size = \"o_cmd_nbytes\", \
         rd_valid = \"i_rd_valid\", rd_ready = \"o_rd_ready\", \
         rd_data = \"i_rd_data\", rd_last = \"i_rd_last\", rd_error = \"i_rd_error\" }\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let errs = offset_of(&map, "o_errs");
    let (start, addr, nbytes, busy, sum, beats, maddr, mdata, depth, oor, delay, jitter) = (
        offset_of(&map, "i_start"),
        offset_of(&map, "i_addr"),
        offset_of(&map, "i_nbytes"),
        offset_of(&map, "o_busy"),
        offset_of(&map, "o_sum"),
        offset_of(&map, "o_beats"),
        offset_of(&map, "hmem_maddr"),
        offset_of(&map, "hmem_mdata"),
        offset_of(&map, "hmem_depth"),
        offset_of(&map, "hmem_oor"),
        offset_of(&map, "hmem_delay"),
        offset_of(&map, "hmem_jitter"),
    );

    let tb = format!(
        r#"
#[test(dma_over_the_window)]
module dma_over_the_window {{
{BUS}
    initial {{
        start();

        $assert(rd({depth}) == 8);
        $assert(rd({oor}) == 0);

        // Put a pattern. An entry is 64 bits: writing low then high commits
        // it and advances the address. Entry i gets i+1.
        wr({maddr}, 0);
        for i in 0..8 {{
            wr({mdata}, i + 1);
            wr({mdata} + 4, 0);
        }}
        // The address wraps at the depth. For 8 entries the address register
        // is 3 bits, so after 8 writes it is 0 again.
        $assert(rd({maddr}) == 0);

        // Read 4 entries (32 bytes) from the start. 1+2+3+4 = 10.
        wr({addr}, 0);
        wr({addr} + 4, 0);
        wr({nbytes}, 32);
        wr({start}, 1);
        wr({start}, 0);
        for _i in 0..200 {{
            if rd({busy}) == 0 {{
                break;
            }}
        }}
        $assert(rd({beats}) == 4);
        // Check the value too. A count alone matches even if one beat is off.
        $assert(rd({sum}) == 10);
        $assert(rd({sum} + 4) == 0);
        // All requests were in range, so the out-of-range count stays 0.
        $assert(rd({oor}) == 0);

        // Run the same transfer again with added stalls. The stand-in is fast
        // and regular, so without this, stalls would never be tested.
        wr({delay}, 12);
        wr({jitter}, 1);
        wr({start}, 1);
        wr({start}, 0);
        for _i in 0..400 {{
            if rd({busy}) == 0 {{
                break;
            }}
        }}
        // The result is the same.
        $assert(rd({beats}) == 4);
        $assert(rd({sum}) == 10);
        $assert(rd({errs}) == 0);
        $assert(rd({oor}) == 0);

        // Read 4 entries from entry 6: only 6 and 7 are inside. The other two
        // come back as error beats, and the last one still ends the transfer,
        // so the DUT is not left waiting. 7 + 8 from the good beats.
        wr({delay}, 0);
        wr({addr}, 48);
        wr({start}, 1);
        wr({start}, 0);
        for _i in 0..200 {{
            if rd({busy}) == 0 {{
                break;
            }}
        }}
        $assert(rd({busy}) == 0);
        $assert(rd({beats}) == 4);
        $assert(rd({errs}) == 2);
        $assert(rd({sum}) == 15);
        $assert(rd({oor}) == 1);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// Checks the write side through the backdoor.
///
/// The DUT writes 3 beats to the host memory stand-in, and the host reads them
/// back through the backdoor. Without the backdoor, there is no way to see
/// what the DUT wrote.
#[test]
fn a_dma_write_is_read_back_through_the_backdoor() {
    let dut = r#"
module dut_top (
    i_clk          : input  clock    ,
    i_rst          : input  reset    ,
    i_start        : input  logic    ,
    i_addr         : input  logic<64>,
    i_nbytes       : input  logic<32>,
    o_busy         : output logic    ,
    o_dones        : output logic<32>,
    o_derrs        : output logic<32>,
    o_cmd_valid    : output logic    ,
    i_cmd_ready    : input  logic    ,
    o_cmd_addr     : output logic<64>,
    o_cmd_nbytes   : output logic<32>,
    o_wr_valid     : output logic    ,
    i_wr_ready     : input  logic    ,
    o_wr_data      : output logic<64>,
    o_wr_strb      : output logic<8> ,
    o_wr_last      : output logic    ,
    i_wr_done_valid: input  logic    ,
    i_wr_done_error: input  logic    ,
) {
    const S_IDLE: logic<2> = 2'd0;
    const S_CMD : logic<2> = 2'd1;
    const S_DATA: logic<2> = 2'd2;

    var state: logic<2> ;
    var left : logic<32>;
    var n    : logic<32>;
    var bytes: logic<32>;
    var dones: logic<32>;
    var derrs: logic<32>;

    always_comb {
        o_cmd_valid = state == S_CMD;
        o_cmd_addr  = i_addr;
        // **The port counts bytes, not beats.** Handing it the beat count asks
        // for one beat and the transfer ends after one.
        o_cmd_nbytes = bytes;
        o_wr_valid   = state == S_DATA;
        // Beat i writes 0xa50 + i, so each position has its own value.
        o_wr_data = {52'b0, 12'ha50} + {32'b0, n - left};
        // Beat 0 writes all bytes; later beats write only the low 4 bytes. If
        // the high bytes stay, the strobe works.
        o_wr_strb = if left == n ? 8'hff : 8'h0f;
        o_wr_last = left == 1;
        o_busy    = state != S_IDLE;
        o_dones   = dones;
        o_derrs   = derrs;
    }

    always_ff {
        if_reset {
            state = S_IDLE;
            left  = 0;
            n     = 0;
            bytes = 0;
            dones = 0;
            derrs = 0;
        } else {
            if i_wr_done_valid {
                dones = dones + 1;
                if i_wr_done_error {
                    derrs = derrs + 1;
                }
            }
            case state {
                S_IDLE: {
                    if i_start && i_nbytes != 0 {
                        bytes = i_nbytes;
                        n     = i_nbytes >> 3;
                        left  = i_nbytes >> 3;
                        state = S_CMD;
                    }
                }
                S_CMD: {
                    if i_cmd_ready {
                        state = S_DATA;
                    }
                }
                S_DATA: {
                    if i_wr_ready {
                        left = left - 1;
                        if left == 1 {
                            state = S_IDLE;
                        }
                    }
                }
                default: {
                    state = S_IDLE;
                }
            }
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [bundle.ctl]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\n\
         ports = [\"i_start\", \"i_addr\", \"i_nbytes\", \"o_busy\", \"o_dones\", \"o_derrs\"]\n\n\
         [bundle.hmem]\nbacking = \"bram\"\ndepth = 8\n\
         ports = { wr_cmd_valid = \"o_cmd_valid\", wr_cmd_ready = \"i_cmd_ready\", \
         wr_cmd_addr = \"o_cmd_addr\", wr_cmd_size = \"o_cmd_nbytes\", \
         wr_valid = \"o_wr_valid\", wr_ready = \"i_wr_ready\", \
         wr_data = \"o_wr_data\", wr_strb = \"o_wr_strb\", wr_last = \"o_wr_last\", \
         wr_done_valid = \"i_wr_done_valid\", wr_done_error = \"i_wr_done_error\" }\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let derrs = offset_of(&map, "o_derrs");
    let (start, addr, nbytes, busy, dones, maddr, mdata, oor) = (
        offset_of(&map, "i_start"),
        offset_of(&map, "i_addr"),
        offset_of(&map, "i_nbytes"),
        offset_of(&map, "o_busy"),
        offset_of(&map, "o_dones"),
        offset_of(&map, "hmem_maddr"),
        offset_of(&map, "hmem_mdata"),
        offset_of(&map, "hmem_oor"),
    );

    let tb = format!(
        r#"
#[test(dma_write_over_the_window)]
module dma_write_over_the_window {{
{BUS}
    initial {{
        start();

        // Prepare the strobe check: mark the high 4 bytes of entry 3. From
        // beat 1 on, the DUT writes only the low 4 bytes, so a full write
        // would erase the mark.
        wr({maddr}, 3);
        wr({mdata}, 32'h0000_0000);
        wr({mdata} + 4, 32'hdead_beef);

        // Let the DUT write 3 beats from entry 2.
        wr({addr}, 16);
        wr({addr} + 4, 0);
        wr({nbytes}, 24);
        wr({start}, 1);
        wr({start}, 0);
        for _i in 0..200 {{
            if rd({busy}) == 0 {{
                break;
            }}
        }}
        // A done came back, so the write side can finish the transfer.
        $assert(rd({dones}) != 0);

        // Read back through the backdoor.
        wr({maddr}, 2);
        $assert(rd({mdata}) == 32'ha50);
        wr({maddr}, 3);
        $assert(rd({mdata}) == 32'ha51);
        // The high 4 bytes are unchanged, so the strobe works.
        $assert(rd({mdata} + 4) == 32'hdead_beef);
        wr({maddr}, 4);
        $assert(rd({mdata}) == 32'ha52);
        // Nothing outside the transfer changed.
        wr({maddr}, 5);
        $assert(rd({mdata}) == 0);

        $assert(rd({derrs}) == 0);
        $assert(rd({oor}) == 0);

        // Write 3 beats from entry 6: the third is past the end. The write
        // still ends, and says that it did not land whole.
        wr({addr}, 48);
        wr({start}, 1);
        wr({start}, 0);
        for _i in 0..200 {{
            if rd({dones}) == 2 {{
                break;
            }}
        }}
        $assert(rd({dones}) == 2);
        $assert(rd({derrs}) == 1);
        $assert(rd({oor}) == 1);
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);

    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// An `access = "region"` window works in simulation.
///
/// Three checks: what is written to the region reads back from it, registers
/// in the same window are not affected, and the DUT sees the content. The
/// third one fails if the decode does not reach the right memory entry.
#[test]
fn a_region_reaches_the_same_memory_the_dut_reads() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_run       : input  logic    ,
    o_imem_addr : output logic<8> ,
    i_imem_rdata: input  logic<32>,
    o_last      : output logic<32>,
) {
    var addr: logic<8>;
    always_ff {
        if_reset {
            addr   = 0;
            o_last = 0;
        } else if i_run {
            addr   = addr + 1;
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = addr;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"word\"\ndepth = 256\naccess = \"region\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, run, last, depth) = (
        region_base(&map, "imem"),
        offset_of(&map, "i_run"),
        offset_of(&map, "o_last"),
        offset_of(&map, "imem_depth"),
    );
    // The region is at the low end of the window, and the registers are above
    // it. The checks below depend on this.
    assert_eq!(base, 0, "{map:#?}");
    assert!(run > base, "{map:#?}");

    let tb = format!(
        r#"
#[test(region_window)]
module region_window {{
{BUS}
    initial {{
        start();

        // The depth register is not affected by the region.
        $assert(rd({depth}) == 256);

        // Write to the region and read it back. The address is the window
        // offset. 16 entries are written so that the DUT, run below, stops
        // inside the written values wherever it stops. How far it goes
        // depends on bus timing, so the check does not depend on it.
        for i in 0..16 {{
            wr({base} + i * 4, 32'hc0de_0000 + i);
        }}
        for i in 0..16 {{
            $assert(rd({base} + i * 4) == 32'hc0de_0000 + i);
        }}
        $display("region[0] = %h  region[15] = %h", rd({base}), rd({base} + 60));

        // The host writes where the DUT reads. The DUT walks one entry per
        // cycle and puts the value on o_last. Check only the upper half.
        wr({run}, 1);
        clk.next(1);
        wr({run}, 0);
        clk.next(4);
        // A call result cannot be sliced, so store it first.
        var seen: logic<32>;
        seen = rd({last});
        $display("o_last = %h", seen);
        $assert(seen[31:16] == 16'hc0de);

        // Registers outside the region are not affected by the writes.
        $assert(rd({depth}) == 256);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A region whose entry spans two window words.
///
/// A write covers only part of the entry, so the host says which bytes to
/// write (`i_hwstrb` of `hns::mem`). Without that, writing the low word
/// destroys the high word. This test catches it.
#[test]
fn a_region_whose_entry_spans_two_words_writes_only_the_word_asked_for() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_run       : input  logic    ,
    o_imem_addr : output logic<8> ,
    i_imem_rdata: input  logic<64>,
    o_last      : output logic<64>,
) {
    var addr: logic<8>;
    always_ff {
        if_reset {
            addr   = 0;
            o_last = 0;
        } else if i_run {
            addr   = addr + 1;
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = addr;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"word\"\ndepth = 64\naccess = \"region\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, run, last) = (
        region_base(&map, "imem"),
        offset_of(&map, "i_run"),
        offset_of(&map, "o_last"),
    );

    let tb = format!(
        r#"
#[test(wide_region_window)]
module wide_region_window {{
{BUS}
    initial {{
        start();

        // Write only the low word of entry 0. The high word is not touched.
        wr({base} + 0, 32'haaaa_1111);
        $assert(rd({base} + 0) == 32'haaaa_1111);

        // Write the high word. The low word must stay; if it changes, the
        // strobe does not work.
        wr({base} + 4, 32'hbbbb_2222);
        $assert(rd({base} + 0) == 32'haaaa_1111);
        $assert(rd({base} + 4) == 32'hbbbb_2222);

        // The next entry is independent too.
        wr({base} + 8, 32'hcccc_3333);
        wr({base} + 12, 32'hdddd_4444);
        $assert(rd({base} + 0) == 32'haaaa_1111);
        $assert(rd({base} + 4) == 32'hbbbb_2222);
        $assert(rd({base} + 8) == 32'hcccc_3333);
        $assert(rd({base} + 12) == 32'hdddd_4444);

        // The DUT reads all 64 bits. The window shows them as two words.
        wr({run}, 1);
        clk.next(1);
        wr({run}, 0);
        clk.next(4);
        $display("o_last = %h %h", rd({last} + 4), rd({last}));

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// An addressable slave interface in the DUT.
///
/// The window bus connects to the DUT directly. Two checks: a write lands at
/// that address inside the DUT, and the identity header in the same window is
/// not affected. The address is a word index, so the DUT gets the window
/// offset divided by 4.
#[test]
fn a_slave_interface_the_host_drives_reaches_the_dut() {
    let dut = r#"
module dut_top (
    i_clk      : input  clock    ,
    i_rst      : input  reset    ,
    i_csr_addr : input  logic<4> ,
    i_csr_wdata: input  logic<32>,
    i_csr_we   : input  logic    ,
    o_csr_rdata: output logic<32>,
) {
    var mem: logic<32> [16];
    always_ff {
        if i_csr_we {
            mem[i_csr_addr] = i_csr_wdata;
        }
        o_csr_rdata = mem[i_csr_addr];
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"slave\"\nports = { addr = \"i_csr_addr\", wdata = \"i_csr_wdata\", we = \"i_csr_we\", rdata = \"o_csr_rdata\" }\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, magic) = (region_base(&map, "csr"), offset_of(&map, "harness_magic"));
    // 16 words = 64 bytes, at the low end of the window. The header is at the end.
    assert_eq!(base, 0, "{map:#?}");
    assert!(magic > 60, "{map:#?}");

    let tb = format!(
        r#"
#[test(slave_window)]
module slave_window {{
{BUS}
    initial {{
        start();

        // Write and read. The address is the window offset.
        for i in 0..8 {{
            wr({base} + i * 4, 32'h5a5a_0000 + i);
        }}
        for i in 0..8 {{
            $assert(rd({base} + i * 4) == 32'h5a5a_0000 + i);
        }}
        $display("slave[0] = %h  slave[7] = %h", rd({base}), rd({base} + 28));

        // The identity header is not affected. This fails if the decode
        // reaches into the reserved area.
        $assert(rd({magic}) == 32'h5648524e);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `slave` RAM ports with other latencies and a narrow register.
///
/// `comb` answers in the same cycle (`latency = 0`), so the harness holds the
/// answer. `pipe` answers 3 cycles later through a pipeline that runs every
/// cycle, so the harness must take the word from exactly 3 cycles after the
/// address. `nar` is 8 bits wide: it takes the low byte of a write and reads
/// back with zeros above it.
#[test]
fn slaves_with_other_latencies_and_widths_answer_right() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_comb_addr : input  logic<3> ,
    i_comb_wdata: input  logic<32>,
    i_comb_we   : input  logic    ,
    o_comb_rdata: output logic<32>,
    i_pipe_addr : input  logic<3> ,
    i_pipe_wdata: input  logic<32>,
    i_pipe_we   : input  logic    ,
    o_pipe_rdata: output logic<32>,
    i_nar_addr : input  logic<2> ,
    i_nar_wdata: input  logic<8> ,
    i_nar_we   : input  logic    ,
    o_nar_rdata: output logic<8> ,
) {
    var comb: logic<32> [8];
    var pipe: logic<32> [8];
    var nar : logic<8>  [4];
    var p1  : logic<32>     ;
    var p2  : logic<32>     ;

    assign o_comb_rdata = comb[i_comb_addr];
    always_ff {
        if i_comb_we {
            comb[i_comb_addr] = i_comb_wdata;
        }
        if i_pipe_we {
            pipe[i_pipe_addr] = i_pipe_wdata;
        }
        // Three stages, each a different value, so an answer taken a cycle
        // early or late shows.
        p1           = pipe[i_pipe_addr];
        p2           = p1 + 1;
        o_pipe_rdata = p2 + 1;
        if i_nar_we {
            nar[i_nar_addr] = i_nar_wdata;
        }
        o_nar_rdata = nar[i_nar_addr];
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
[bundle.comb]\nbacking = \"slave\"\nlatency = 0\nports = { addr = \"i_comb_addr\", wdata = \"i_comb_wdata\", we = \"i_comb_we\", rdata = \"o_comb_rdata\" }\n\n\
[bundle.pipe]\nbacking = \"slave\"\nlatency = 3\nports = { addr = \"i_pipe_addr\", wdata = \"i_pipe_wdata\", we = \"i_pipe_we\", rdata = \"o_pipe_rdata\" }\n\n\
[bundle.nar]\nbacking = \"slave\"\nlatency = 1\nports = { addr = \"i_nar_addr\", wdata = \"i_nar_wdata\", we = \"i_nar_we\", rdata = \"o_nar_rdata\" }\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (comb, pipe, nar) = (
        region_base(&map, "comb"),
        region_base(&map, "pipe"),
        region_base(&map, "nar"),
    );

    let tb = format!(
        r#"
#[test(slave_latencies)]
module slave_latencies {{
{BUS}
    initial {{
        start();

        for i in 0..8 {{
            wr({comb} + i * 4, 32'h1111_0000 + i);
            wr({pipe} + i * 4, 32'h2222_0000 + i * 16);
        }}
        for i in 0..8 {{
            $assert(rd({comb} + i * 4) == 32'h1111_0000 + i);
            // The pipeline adds 2 on the way out.
            $assert(rd({pipe} + i * 4) == 32'h2222_0002 + i * 16);
        }}
        $display("comb[3] = %h  pipe[3] = %h", rd({comb} + 12), rd({pipe} + 12));

        // Only the low byte goes in; the rest reads as zeros.
        wr({nar} + 4, 32'hdead_be5a);
        $display("nar[1] = %h", rd({nar} + 4));
        $assert(rd({nar} + 4) == 32'h0000_005a);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// An AXI4 register file in the DUT (`slave` on a `::slave` port).
///
/// The bus is 64 bits, so each window word is half a beat: a write sets only
/// its 4 strobe bits, and a read takes its half of the beat. The stand-in
/// answers reads 2 cycles late and counts them in its last register. Three
/// checks: writes land in the right half, reads come back, and each window
/// read is exactly one AXI4 read.
#[test]
fn an_axi4_slave_is_driven_one_beat_per_window_access() {
    let dut = r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    csr  : modport $std::axi4_if::<$std::axi4_pkg::<8, 8, 4, 1, 1, 1, 1, 1>>::slave,
) {
    var regs : logic<64> [31];
    var reads: logic<32>      ;

    var w_open: logic   ;
    var w_addr: logic<5>;
    var b_out : logic   ;
    var r_wait: logic<2>;
    var r_addr: logic<5>;
    var r_out : logic   ;
    var r_data: logic<64>;
    var bid   : logic<4>;
    var rid   : logic<4>;

    always_comb {
        csr.awready = !w_open && !b_out;
        csr.wready  = w_open;
        csr.bvalid  = b_out;
        csr.bresp   = $std::axi4_config::resp_variants::OKAY;
        csr.bid     = bid;
        csr.buser   = 0;
        csr.arready = r_wait == 0 && !r_out;
        csr.rvalid  = r_out;
        csr.rdata   = r_data;
        csr.rresp   = $std::axi4_config::resp_variants::OKAY;
        csr.rid     = rid;
        csr.rlast   = 1;
        csr.ruser   = 0;
    }

    always_ff {
        if_reset {
            reads  = 0;
            w_open = 0;
            w_addr = 0;
            b_out  = 0;
            r_wait = 0;
            r_addr = 0;
            r_out  = 0;
            r_data = 0;
            bid    = 0;
            rid    = 0;
        } else {
            if csr.awvalid && csr.awready {
                w_open = 1;
                w_addr = csr.awaddr[7:3];
                bid    = csr.awid;
            }
            if csr.wvalid && csr.wready {
                w_open = 0;
                b_out  = 1;
                for i in 0..8 {
                    if csr.wstrb[i] {
                        regs[w_addr][i * 8+:8] = csr.wdata[i * 8+:8];
                    }
                }
            }
            if csr.bvalid && csr.bready {
                b_out = 0;
            }
            if csr.arvalid && csr.arready {
                r_wait = 2;
                r_addr = csr.araddr[7:3];
                rid    = csr.arid;
            } else if r_wait != 0 {
                r_wait -= 1;
                if r_wait == 1 {
                    r_out  = 1;
                    r_data = if r_addr == 31 ? {32'h0, reads} : regs[r_addr];
                    reads += 1;
                }
            }
            if csr.rvalid && csr.rready {
                r_out = 0;
            }
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\nbacking = \"slave\"\nports = [\"csr\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let region = map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|region| region["name"] == "csr")
        .unwrap();
    assert_eq!(region["kind"], "dut", "{map:#?}");
    assert_eq!(region["size_bytes"], 256, "{map:#?}");
    let base = region_base(&map, "csr");
    // Register 2 is bytes 16..24: its low word at 16, its high word at 20.
    // The read count is the low word of register 31.
    let (lo, hi, count) = (base + 16, base + 20, base + 31 * 8);
    let magic = offset_of(&map, "harness_magic");

    let tb = format!(
        r#"
#[test(axi_slave_window)]
module axi_slave_window {{
{BUS}
    var first : logic<32>;
    var second: logic<32>;

    initial {{
        start();

        wr({lo}, 32'h1111_2222);
        wr({hi}, 32'h3333_4444);
        $assert(rd({lo}) == 32'h1111_2222);
        $assert(rd({hi}) == 32'h3333_4444);
        // Writing the high word left the low one alone.
        $assert(rd({lo}) == 32'h1111_2222);

        first  = rd({count});
        second = rd({count});
        $display("reads counted: %0d then %0d", first, second);
        $assert(second == first + 1);

        $assert(rd({magic}) == 32'h5648524e);
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// The part of the pzcorebus package that the harness touches: the interface,
/// the 13-argument package and the enums. It is a project of its own, because
/// the DUT and the harness name the interface through the project that has it.
const COREBUS_STUB: &str = r#"
pub package pzcorebus_common_pkg {
    enum pzcorebus_profile: logic<2> {
        CSR,
        MEMORY,
    }

    enum pzcorebus_mcmd: logic<4> {
        NULL     = 4'b0000,
        WRITE    = 4'b0100,
        READ     = 4'b1001,
        WRITE_NP = 4'b1100,
        BROADCAST = 4'b0101,
        ATOMIC_NP = 4'b1110,
    }

    enum pzcorebus_sresp: logic {
        RESPONSE           = 1'b0,
        RESPONSE_WITH_DATA = 1'b1,
    }
}

pub proto package pzcorebus_proto_pkg {
    type pzcorebus_mcmd;
    type pzcorebus_mid;
    type pzcorebus_maddr;
    type pzcorebus_mlength;
    type pzcorebus_mparam;
    type pzcorebus_minfo;
    type pzcorebus_mdata;
    type pzcorebus_mdata_byteen;
    type pzcorebus_mdata_last;
    type pzcorebus_sresp;
    type pzcorebus_sid;
    type pzcorebus_serror;
    type pzcorebus_sdata;
    type pzcorebus_sinfo;
    type pzcorebus_sresp_uniten;
    type pzcorebus_sresp_last;
}

pub package pzcorebus_pkg::<
    profile             : pzcorebus_common_pkg::pzcorebus_profile,
    id_width            : u32,
    address_width       : u32,
    data_width          : u32,
    use_byte_enable     : bbool,
    max_length          : u32,
    atomic_command_width: u32,
    message_code_width  : u32,
    request_info_width  : u32,
    response_info_width : u32,
    unit_data_width     : u32,
    max_data_width      : u32,
    response_boundary   : u32,
> for pzcorebus_proto_pkg {
    type pzcorebus_mcmd        = pzcorebus_common_pkg::pzcorebus_mcmd ;
    type pzcorebus_mid         = logic<id_width>                      ;
    type pzcorebus_maddr       = logic<address_width>                 ;
    type pzcorebus_mlength     = logic<4>                             ;
    type pzcorebus_mparam      = logic<4>                             ;
    type pzcorebus_minfo       = logic<4>                             ;
    type pzcorebus_mdata       = logic<data_width>                    ;
    type pzcorebus_mdata_byteen = logic<data_width / 8>               ;
    type pzcorebus_mdata_last  = logic                                ;
    type pzcorebus_sresp       = pzcorebus_common_pkg::pzcorebus_sresp;
    type pzcorebus_sid         = logic<id_width>                      ;
    type pzcorebus_serror      = logic                                ;
    type pzcorebus_sdata       = logic<data_width>                    ;
    type pzcorebus_sinfo       = logic<4>                             ;
    type pzcorebus_sresp_uniten = logic<4>                            ;
    type pzcorebus_sresp_last  = logic                                ;
}

pub interface pzcorebus_if::<PKG: pzcorebus_proto_pkg> {
    var scmd_accept : logic                      ;
    var mcmd_valid  : logic                      ;
    var mcmd        : PKG::pzcorebus_mcmd        ;
    var mid         : PKG::pzcorebus_mid         ;
    var maddr       : PKG::pzcorebus_maddr       ;
    var mlength     : PKG::pzcorebus_mlength     ;
    var mparam      : PKG::pzcorebus_mparam      ;
    var minfo       : PKG::pzcorebus_minfo       ;
    var sdata_accept: logic                      ;
    var mdata_valid : logic                      ;
    var mdata       : PKG::pzcorebus_mdata       ;
    var mdata_byteen: PKG::pzcorebus_mdata_byteen;
    var mdata_last  : PKG::pzcorebus_mdata_last  ;
    var mresp_accept: logic                      ;
    var sresp_valid : logic                      ;
    var sresp       : PKG::pzcorebus_sresp       ;
    var sid         : PKG::pzcorebus_sid         ;
    var serror      : PKG::pzcorebus_serror      ;
    var sdata       : PKG::pzcorebus_sdata       ;
    var sinfo       : PKG::pzcorebus_sinfo       ;
    var sresp_uniten: PKG::pzcorebus_sresp_uniten;
    var sresp_last  : PKG::pzcorebus_sresp_last  ;

    /// The beats of the command. The real interface works it out from the unit
    /// size; here `mlength` is the count.
    function get_mburst_length() -> logic<8> {
        return {4'b0, mlength};
    }

    modport master {
        scmd_accept : input ,
        mcmd_valid  : output,
        mcmd        : output,
        mid         : output,
        maddr       : output,
        mlength     : output,
        mparam      : output,
        minfo       : output,
        sdata_accept: input ,
        mdata_valid : output,
        mdata       : output,
        mdata_byteen: output,
        mdata_last  : output,
        mresp_accept: output,
        sresp_valid : input ,
        sresp       : input ,
        sid         : input ,
        serror      : input ,
        sdata       : input ,
        sinfo       : input ,
        sresp_uniten: input ,
        sresp_last  : input ,
    }

    modport slave {
        ..converse(master)
    }
}
"#;

/// A fixture whose DUT uses the stand-in pzcorebus (`cbstub`, a project of its
/// own beside it).
fn corebus_fixture(harness_toml: &str, dut: &str) -> tempfile::TempDir {
    let dir = corebus_project(harness_toml, dut);
    gen_for_sim(dir.path());
    dir
}

/// The same, before `gen`.
fn corebus_project(harness_toml: &str, dut: &str) -> tempfile::TempDir {
    let veryl_toml = veryl_toml().replace(
        "\n\n[lint.portability]",
        "\ncbstub = { path = \"cbstub\" }\n\n[lint.portability]",
    );
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("cbstub").join("src")).unwrap();
    fs::write(
        dir.path().join("cbstub").join("Veryl.toml"),
        "[project]\nname = \"cbstub\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("cbstub").join("src").join("cbstub.veryl"),
        COREBUS_STUB,
    )
    .unwrap();
    fs::write(dir.path().join("Veryl.toml"), &veryl_toml).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src").join("dut_top.veryl"), dut).unwrap();
    dir
}

/// A pzcorebus CSR slave of the DUT: one register file that counts its reads in
/// the last word. The host reaches it through `hns::corebus_host`.
#[test]
fn a_pzcorebus_slave_is_driven_one_command_per_window_access() {
    let dut = r#"
module dut_top (
    i_clk : input  clock,
    i_rst : input  reset,
    csr_if: modport cbstub::pzcorebus_if::<
        cbstub::pzcorebus_pkg::<cbstub::pzcorebus_common_pkg::pzcorebus_profile::CSR, 8, 12, 32, false, 1, 0, 0, 0, 0, 32, 32, 0>
    >::slave,
) {
    var mem       : logic<32> [1024];
    var reads     : logic<32>       ;
    var resp_valid: logic           ;
    var resp_data : logic<32>       ;
    var resp_id   : logic<8>        ;
    var resp_read : logic           ;

    let accept: logic     = !resp_valid || csr_if.mresp_accept;
    let fire  : logic     = csr_if.mcmd_valid && accept;
    let index : logic<10> = csr_if.maddr[11:2];

    assign csr_if.scmd_accept  = accept;
    assign csr_if.sdata_accept = 1;
    assign csr_if.sresp_valid  = resp_valid;
    assign csr_if.sresp        = if resp_read ? cbstub::pzcorebus_common_pkg::pzcorebus_sresp::RESPONSE_WITH_DATA : cbstub::pzcorebus_common_pkg::pzcorebus_sresp::RESPONSE;
    assign csr_if.sid          = resp_id;
    assign csr_if.serror       = 0;
    assign csr_if.sdata        = resp_data;
    assign csr_if.sinfo        = 0;
    assign csr_if.sresp_uniten = 0;
    assign csr_if.sresp_last   = 1;

    always_ff {
        if_reset {
            reads      = 0;
            resp_valid = 0;
            resp_data  = 0;
            resp_id    = 0;
            resp_read  = 0;
        } else {
            if csr_if.mresp_accept {
                resp_valid = 0;
            }
            if fire {
                resp_valid = 1;
                resp_id    = csr_if.mid;
                case csr_if.mcmd {
                    cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::WRITE_NP: {
                        resp_read = 0;
                    }
                    cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::READ: {
                        resp_read = 1;
                        resp_data = if index == 1023 ? reads : mem[index];
                        reads     = reads + 1;
                    }
                    default: {
                        resp_valid = 0;
                    }
                }
            }
        }
    }

    // Storage has no reset, as in a real register file.
    always_ff {
        if fire && csr_if.mcmd == cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::WRITE_NP {
            mem[index] = csr_if.mdata;
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\nbacking = \"slave\"\nports = [\"csr_if\"]\n";
    let dir = corebus_fixture(manifest, dut);

    let map = offsets(dir.path());
    let region = map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|region| region["name"] == "csr")
        .unwrap();
    assert_eq!(region["kind"], "dut", "{map:#?}");
    assert_eq!(region["size_bytes"], 4096, "{map:#?}");
    let base = region_base(&map, "csr");
    let (word4, last_word, count) = (base + 16, base + 4092 - 4, base + 4092);
    let magic = offset_of(&map, "harness_magic");

    let tb = format!(
        r#"
#[test(corebus_slave_window)]
module corebus_slave_window {{
{BUS}
    var first : logic<32>;
    var second: logic<32>;

    initial {{
        start();

        wr({word4}, 32'h1111_2222);
        wr({last_word}, 32'h3333_4444);
        $assert(rd({word4}) == 32'h1111_2222);
        $assert(rd({last_word}) == 32'h3333_4444);
        // The second write did not overwrite the first.
        $assert(rd({word4}) == 32'h1111_2222);

        // One window read is one command: the count moves by one.
        first  = rd({count});
        second = rd({count});
        $display("reads counted: %0d then %0d", first, second);
        $assert(second == first + 1);

        $assert(rd({magic}) == 32'h5648524e);
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A pzcorebus memory-profile slave of the DUT (a 64-bit register file with
/// its data on its own channel), driven from the window. Each window access is
/// one single-beat command; a write sets only the 4 bytes of its word.
#[test]
fn a_pzcorebus_memory_slave_is_driven_one_word_per_window_access() {
    let dut = r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    pio  : modport cbstub::pzcorebus_if::<
        cbstub::pzcorebus_pkg::<cbstub::pzcorebus_common_pkg::pzcorebus_profile::MEMORY, 4, 16, 64, true, 8, 0, 0, 0, 0, 64, 64, 0>
    >::slave,
) {
    var mem       : logic<64> [256];
    var reads     : logic<32>      ;
    var have_wr   : logic          ;
    var idx       : logic<8>       ;
    var rid       : logic<4>       ;
    var resp_valid: logic          ;
    var resp_read : logic          ;
    var rdata     : logic<64>      ;

    let take_cmd : logic = pio.mcmd_valid && !have_wr && !resp_valid;
    let take_data: logic = have_wr && pio.mdata_valid;

    assign pio.scmd_accept  = !have_wr && !resp_valid;
    assign pio.sdata_accept = have_wr;
    assign pio.sresp_valid  = resp_valid;
    assign pio.sresp        = if resp_read ? cbstub::pzcorebus_common_pkg::pzcorebus_sresp::RESPONSE_WITH_DATA : cbstub::pzcorebus_common_pkg::pzcorebus_sresp::RESPONSE;
    assign pio.sid          = rid;
    assign pio.serror       = 0;
    assign pio.sdata        = rdata;
    assign pio.sinfo        = 0;
    assign pio.sresp_uniten = 0;
    assign pio.sresp_last   = 1;

    always_ff {
        if_reset {
            reads      = 0;
            have_wr    = 0;
            idx        = 0;
            rid        = 0;
            resp_valid = 0;
            resp_read  = 0;
            rdata      = 0;
        } else {
            if resp_valid && pio.mresp_accept {
                resp_valid = 0;
            }
            if take_cmd {
                idx = pio.maddr[10:3];
                rid = pio.mid;
                if pio.mcmd == cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::READ {
                    resp_valid = 1;
                    resp_read  = 1;
                    rdata      = if pio.maddr[10:3] == 255 ? {32'h0, reads} : mem[pio.maddr[10:3]];
                    reads      = reads + 1;
                } else {
                    have_wr = 1;
                }
            }
            if take_data {
                have_wr    = 0;
                resp_valid = 1;
                resp_read  = 0;
            }
        }
    }

    // Storage has no reset, as in a real register file.
    always_ff {
        if take_data {
            for i in 0..8 {
                if pio.mdata_byteen[i] {
                    mem[idx][i * 8+:8] = pio.mdata[i * 8+:8];
                }
            }
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.pio]\nbacking = \"slave\"\nports = [\"pio\"]\n";

    let dir = corebus_fixture(manifest, dut);
    let map = offsets(dir.path());
    let base = region_base(&map, "pio");
    let (lo, hi, count) = (base + 0x10, base + 0x14, base + 0x7f8);

    let tb = format!(
        r#"
#[test(corebus_memory_slave)]
module corebus_memory_slave {{
{BUS}
    var first : logic<32>;
    var second: logic<32>;

    initial {{
        start();

        wr({lo}, 32'h1111_2222);
        wr({hi}, 32'h3333_4444);
        // Each write set only its own word of the 64-bit entry.
        $assert(rd({lo}) == 32'h1111_2222);
        $assert(rd({hi}) == 32'h3333_4444);

        first  = rd({count});
        second = rd({count});
        $display("reads counted: %0d then %0d", first, second);
        $assert(second == first + 1);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A pzcorebus memory master of the DUT. It writes four beats (posted), two
/// more (non-posted, and waits for the answer), then reads both back and
/// compares. The host sees the same memory through the region. Then a
/// broadcast and a non-posted atomic: neither is run, the atomic is answered
/// with an error, and both are counted in `ddr_refused`.
#[test]
fn a_pzcorebus_memory_master_shares_its_memory_with_the_host() {
    let dut = r#"
module dut_top (
    i_clk   : input  clock   ,
    i_rst   : input  reset   ,
    i_run   : input  logic   ,
    o_status: output logic<2>,
    mem_if  : modport cbstub::pzcorebus_if::<
        cbstub::pzcorebus_pkg::<cbstub::pzcorebus_common_pkg::pzcorebus_profile::MEMORY, 4, 32, 64, true, 8, 0, 0, 0, 0, 64, 64, 0>
    >::master,
) {
    var phase: logic<4>;
    var beat : logic<4>;
    var ok   : logic   ;
    var done : logic   ;

    function pat (
        k: input logic<4>,
        i: input logic<4>,
    ) -> logic<64> {
        return {24'ha00000, k, i, 24'h100000, k, i};
    }

    let cmd_phase : logic    = phase == 1 || phase == 3 || phase == 6 || phase == 8 || phase == 10 || phase == 12;
    let data_phase: logic    = phase == 2 || phase == 4 || phase == 11 || phase == 13;
    let read_phase: logic    = phase == 7 || phase == 9;
    let refused   : logic    = phase >= 10;
    let k         : logic<4> = if phase <: 5 ? (if phase <: 3 ? 1 : 2) : (if phase <: 8 ? 1 : 2);
    let last_beat : logic    = if refused ? beat == 0 : if k == 1 ? beat == 3 : beat == 1;

    assign o_status = {ok, done};

    assign mem_if.mcmd_valid = cmd_phase;
    assign mem_if.mcmd = if phase == 1 ? cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::WRITE : if phase == 3 ? cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::WRITE_NP : if phase == 10 ? cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::BROADCAST : if phase == 12 ? cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::ATOMIC_NP : cbstub::pzcorebus_common_pkg::pzcorebus_mcmd::READ;
    assign mem_if.mid = 4'h5;
    assign mem_if.maddr = if refused ? 32'h100 : if k == 1 ? 32'h20 : 32'h80;
    assign mem_if.mlength = if refused ? 1 : if k == 1 ? 4 : 2;
    assign mem_if.mparam = 0;
    assign mem_if.minfo = 0;
    assign mem_if.mdata_valid = data_phase;
    assign mem_if.mdata = pat(k, beat);
    assign mem_if.mdata_byteen = '1;
    assign mem_if.mdata_last = last_beat;
    assign mem_if.mresp_accept = 1;

    always_ff {
        if_reset {
            phase = 0;
            beat  = 0;
            ok    = 1;
            done  = 0;
        } else {
            if phase == 0 {
                if i_run {
                    phase = 1;
                }
            } else if cmd_phase {
                if mem_if.scmd_accept {
                    phase = phase + 1;
                    beat  = 0;
                }
            } else if data_phase {
                if mem_if.sdata_accept {
                    beat = beat + 1;
                    if last_beat {
                        phase = phase + 1;
                    }
                }
            } else if phase == 5 {
                if mem_if.sresp_valid {
                    if mem_if.sresp != cbstub::pzcorebus_common_pkg::pzcorebus_sresp::RESPONSE || mem_if.sid != 4'h5 || mem_if.serror == 1 {
                        ok = 0;
                    }
                    phase = 6;
                }
            } else if read_phase {
                if mem_if.sresp_valid {
                    if mem_if.sdata != pat(k, beat) || mem_if.sid != 4'h5 || mem_if.serror == 1 || mem_if.sresp_last != last_beat {
                        ok = 0;
                    }
                    beat = beat + 1;
                    if mem_if.sresp_last == 1 {
                        phase = phase + 1;
                    }
                }
            } else if phase == 14 {
                if mem_if.sresp_valid {
                    if mem_if.sresp != cbstub::pzcorebus_common_pkg::pzcorebus_sresp::RESPONSE_WITH_DATA || mem_if.sid != 4'h5 || mem_if.serror != 1 {
                        ok = 0;
                    }
                    phase = 15;
                }
            } else if phase == 15 {
                done = 1;
            }
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.status]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_status\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\nports = [\"mem_if\"]\n";

    let dir = corebus_fixture(manifest, dut);
    let map = offsets(dir.path());
    let (base, run, status, refused) = (
        region_base(&map, "ddr"),
        offset_of(&map, "i_run"),
        offset_of(&map, "o_status"),
        offset_of(&map, "ddr_refused"),
    );

    let tb = format!(
        r#"
#[test(corebus_memory_master)]
module corebus_memory_master {{
{BUS}
    var seen: logic<32>;

    initial {{
        start();

        wr({run}, 1);
        clk.next(1);
        wr({run}, 0);
        for _i in 0..200 {{
            seen = rd({status});
            if seen[0] {{
                break;
            }}
            clk.next(4);
        }}
        $display("status = %h", seen);
        // Done, and every read came back as written.
        $assert(seen == 3);

        // The host sees the posted burst (address 0x20, 8-byte beats) ...
        $assert(rd({base} + 32'h20) == 32'h1000_0010);
        $assert(rd({base} + 32'h24) == 32'ha000_0010);
        $assert(rd({base} + 32'h38) == 32'h1000_0013);
        $assert(rd({base} + 32'h3c) == 32'ha000_0013);
        // ... and the non-posted one (address 0x80).
        $assert(rd({base} + 32'h80) == 32'h1000_0020);
        $assert(rd({base} + 32'h8c) == 32'ha000_0021);
        // Nothing past the bursts.
        $assert(rd({base} + 32'h40) == 0);
        $assert(rd({base} + 32'h90) == 0);

        // The broadcast and the atomic were not run, and were counted.
        $assert(rd({base} + 32'h100) == 0);
        $assert(rd({refused}) == 2);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A pzcorebus port the harness cannot serve is refused at `gen`, with the
/// error that says why. The DUT only holds the port; it never drives it.
#[test]
fn a_pzcorebus_memory_port_that_cannot_be_served_is_refused() {
    let dut = |modport: &str, profile: &str, atomic: u32| {
        format!(
            r#"
module dut_top (
    i_clk : input clock,
    i_rst : input reset,
    mem_if: modport cbstub::pzcorebus_if::<
        cbstub::pzcorebus_pkg::<cbstub::pzcorebus_common_pkg::pzcorebus_profile::{profile}, 4, 32, 64, true, 8, {atomic}, 0, 0, 0, 64, 64, 0>
    >::{modport},
) {{
}}
"#
        )
    };
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\nports = [\"mem_if\"]\n";
    for (modport, profile, atomic, code) in [
        ("slave", "MEMORY", 0, "corebus_mem_not_a_master"),
        ("master", "CSR", 0, "corebus_mem_unsupported"),
        ("master", "MEMORY", 4, "corebus_mem_unsupported"),
    ] {
        let dir = corebus_project(manifest, &dut(modport, profile, atomic));
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(["gen", "--target", "digilent/arty-a7-35"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string()
            + &String::from_utf8_lossy(&output.stderr);
        assert_ne!(output.status.code(), Some(0), "{modport} {profile}: {text}");
        assert!(text.contains(code), "{modport} {profile} {atomic}: {text}");
    }
}

/// A Debug Module's DMI, an APB slave the harness drives (`dmi`).
///
/// The stand-in counts the reads it answers and stretches each access phase
/// with `pready`. Three checks: a write and a read reach it, each window read
/// is exactly one APB read (a Debug Module read can change state), and the
/// region is marked `dmi` in regs.json so `hio cpu` can find it.
#[test]
fn a_dmi_is_driven_one_apb_transfer_per_window_access() {
    let dut = r#"
module dut_top (
    i_clk        : input  clock    ,
    i_rst        : input  reset    ,
    i_dmi_psel   : input  logic    ,
    i_dmi_penable: input  logic    ,
    i_dmi_pwrite : input  logic    ,
    i_dmi_paddr  : input  logic<9> ,
    i_dmi_pwdata : input  logic<32>,
    o_dmi_prdata : output logic<32>,
    o_dmi_pready : output logic    ,
) {
    var regs : logic<32> [128];
    var reads: logic<32>      ;
    var stall: logic<2>       ;
    let word : logic<7>       = i_dmi_paddr[8:2];
    let done : logic          = i_dmi_psel && i_dmi_penable && o_dmi_pready;

    assign o_dmi_pready = stall == 2;
    // The last word counts the reads before this one.
    assign o_dmi_prdata = if word == 7'h7f ? reads : regs[word];

    always_ff {
        if_reset {
            reads = 0;
            stall = 0;
        } else {
            if i_dmi_psel && i_dmi_penable {
                stall = if o_dmi_pready ? 0 : stall + 1;
            }
            if done && !i_dmi_pwrite {
                reads = reads + 1;
            }
        }
    }
    always_ff {
        if done && i_dmi_pwrite {
            regs[word] = i_dmi_pwdata;
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"dmi\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let region = map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|region| region["name"] == "dmi")
        .unwrap();
    assert_eq!(region["kind"], "dmi", "{map:#?}");
    assert_eq!(region["size_bytes"], 512, "{map:#?}");
    let (base, magic) = (region_base(&map, "dmi"), offset_of(&map, "harness_magic"));
    let (reg4, reg64, count) = (base + 4 * 4, base + 0x40 * 4, base + 0x7f * 4);

    let tb = format!(
        r#"
#[test(dmi_window)]
module dmi_window {{
{BUS}
    var first : logic<32>;
    var second: logic<32>;

    initial {{
        start();

        wr({reg4}, 32'h1234_5678);
        wr({reg64}, 32'h9abc_def0);
        $assert(rd({reg4}) == 32'h1234_5678);
        $assert(rd({reg64}) == 32'h9abc_def0);

        // One window read, one APB read: the count moves by exactly one.
        first  = rd({count});
        second = rd({count});
        $display("reads counted: %0d then %0d", first, second);
        $assert(second == first + 1);

        $assert(rd({magic}) == 32'h5648524e);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `count`: the harness adds up what the DUT reports each cycle, marks the
/// cycle each value is reached, and at the end writes `dmcontrol` to the
/// Debug Module itself (`halt`).
///
/// The stand-in reports 1, 2, 1, 2, ... so the count passes some values
/// without landing on them. Its DMI keeps what is written, so the harness's
/// write shows at `dmcontrol` (DMI address 0x10).
#[test]
fn a_count_marks_its_values_and_halts_through_the_dmi() {
    let dut = r#"
module dut_top (
    i_clk        : input  clock    ,
    i_rst        : input  reset    ,
    o_ret_n      : output logic<2> ,
    i_dmi_psel   : input  logic    ,
    i_dmi_penable: input  logic    ,
    i_dmi_pwrite : input  logic    ,
    i_dmi_paddr  : input  logic<9> ,
    i_dmi_pwdata : input  logic<32>,
    o_dmi_prdata : output logic<32>,
    o_dmi_pready : output logic    ,
) {
    var regs : logic<32> [128];
    var odd  : logic          ;
    let word : logic<7>       = i_dmi_paddr[8:2];

    assign o_ret_n      = if odd ? 2'd2 : 2'd1;
    assign o_dmi_pready = 1;
    assign o_dmi_prdata = regs[word];

    always_ff {
        if_reset {
            odd = 0;
        } else {
            odd = !odd;
        }
    }
    always_ff {
        if i_dmi_psel && i_dmi_penable && i_dmi_pwrite {
            regs[word] = i_dmi_pwdata;
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"dmi\"\n\n[bundle.ret]\nbacking = \"count\"\nports = [\"o_ret_n\"]\nhalt = \"dmi\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let at = |name: &str| offset_of(&map, &format!("ret_{name}"));
    let dmcontrol = region_base(&map, "dmi") + 0x10 * 4;
    let (run, start, end, halt_on, value) = (
        at("run"),
        at("start"),
        at("end"),
        at("halt_on"),
        at("dmcontrol"),
    );
    let (start_hit, start_cycle, start_count) =
        (at("start_hit"), at("start_cycle"), at("start_count"));
    let (end_hit, end_cycle, end_count) = (at("end_hit"), at("end_cycle"), at("end_count"));

    let tb = format!(
        r#"
#[test(count_marks)]
module count_marks {{
{BUS}
    var s_cycle: logic<32>;
    var e_cycle: logic<32>;
    var s_count: logic<32>;
    var e_count: logic<32>;

    initial {{
        start();

        $assert(rd({dmcontrol}) != 32'h8000_0001);
        wr({start}, 100);
        wr({end}, 301);
        wr({halt_on}, 2);
        wr({value}, 32'h8000_0001);
        wr({run}, 1);
        for _i in 0..400 {{
            if rd({end_hit}) == 1 {{
                break;
            }}
        }}
        $assert(rd({start_hit}) == 1 && rd({end_hit}) == 1);
        s_cycle = rd({start_cycle});
        e_cycle = rd({end_cycle});
        s_count = rd({start_count});
        e_count = rd({end_count});
        $display("start: cycle %0d count %0d, end: cycle %0d count %0d", s_cycle, s_count, e_cycle, e_count);
        // 1, 2, 1, 2, ...: 3 every 2 cycles, so 201 more is 134 cycles.
        $assert(s_count >= 100 && s_count <= 101);
        $assert(e_count >= 301 && e_count <= 302);
        $assert(e_cycle - s_cycle == 134);
        $assert(rd({start_cycle} + 4) == 0, "the high word");
        // Only the end halts, and the harness wrote dmcontrol itself.
        $assert(rd({dmcontrol}) == 32'h8000_0001);

        // A new run starts over.
        wr({run}, 0);
        wr({run}, 1);
        $assert(rd({start_hit}) == 0 && rd({end_hit}) == 0);
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// An APB register file in the DUT (`slave` with APB roles).
///
/// The roles come from the `p*` suffixes. The stand-in stretches each access
/// phase with `pready` and ends the transfers to its last word with
/// `pslverr`. Three checks: writes and reads reach it, the region is a plain
/// DUT region (not `dmi`), and each errored transfer is counted once in
/// `csr_slverr`.
#[test]
fn an_apb_slave_is_driven_and_its_errors_are_counted() {
    let dut = r#"
module dut_top (
    i_clk        : input  clock    ,
    i_rst        : input  reset    ,
    i_csr_psel   : input  logic    ,
    i_csr_penable: input  logic    ,
    i_csr_pwrite : input  logic    ,
    i_csr_paddr  : input  logic<6> ,
    i_csr_pwdata : input  logic<32>,
    o_csr_prdata : output logic<32>,
    o_csr_pready : output logic    ,
    o_csr_pslverr: output logic    ,
) {
    var regs : logic<32> [16];
    var stall: logic<2>      ;
    let word : logic<4>      = i_csr_paddr[5:2];
    let done : logic         = i_csr_psel && i_csr_penable && o_csr_pready;

    assign o_csr_pready  = stall == 1;
    assign o_csr_prdata  = regs[word];
    assign o_csr_pslverr = word == 4'hf;

    always_ff {
        if_reset {
            stall = 0;
        } else if i_csr_psel && i_csr_penable {
            stall = if o_csr_pready ? 0 : stall + 1;
        }
    }
    always_ff {
        if done && i_csr_pwrite {
            regs[word] = i_csr_pwdata;
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\nbacking = \"slave\"\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let region = map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|region| region["name"] == "csr")
        .unwrap();
    assert_eq!(region["kind"], "dut", "{map:#?}");
    assert_eq!(region["size_bytes"], 64, "{map:#?}");
    let base = region_base(&map, "csr");
    let (slverr, magic) = (
        offset_of(&map, "csr_slverr"),
        offset_of(&map, "harness_magic"),
    );
    let (reg1, reg15) = (base + 4, base + 15 * 4);

    let tb = format!(
        r#"
#[test(apb_slave_window)]
module apb_slave_window {{
{BUS}
    initial {{
        start();

        wr({reg1}, 32'h1234_5678);
        $assert(rd({reg1}) == 32'h1234_5678);
        $assert(rd({slverr}) == 0);

        // The last word answers with an error: one write, one read.
        wr({reg15}, 32'h9abc_def0);
        $display("errored read: %h", rd({reg15}));
        $assert(rd({slverr}) == 2);
        $assert(rd({reg1}) == 32'h1234_5678);
        $assert(rd({slverr}) == 2);

        $assert(rd({magic}) == 32'h5648524e);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// `reset` on a `dmi` bundle: the Debug Module takes the harness reset, so a
/// `dut_reset` clears the rest of the DUT and leaves the Debug Module's state.
#[test]
fn a_debug_module_on_its_own_reset_keeps_its_state_through_a_dut_reset() {
    let dut = r#"
module dut_top (
    i_clk        : input  clock    ,
    i_rst        : input  reset    ,
    i_dm_rst     : input  reset    ,
    i_dmi_psel   : input  logic    ,
    i_dmi_penable: input  logic    ,
    i_dmi_pwrite : input  logic    ,
    i_dmi_paddr  : input  logic<9> ,
    i_dmi_pwdata : input  logic<32>,
    o_dmi_prdata : output logic<32>,
    o_core       : output logic<32>,
) {
    // Word 0 is Debug Module state, on its own reset. The core counts on
    // the DUT reset.
    var kept : logic<32>;
    var count: logic<32>;
    assign o_dmi_prdata = kept;
    assign o_core       = count;

    always_ff (i_clk, i_dm_rst) {
        if_reset {
            kept = 0;
        } else if i_dmi_psel && i_dmi_penable && i_dmi_pwrite {
            kept = i_dmi_pwdata;
        }
    }
    always_ff (i_clk, i_rst) {
        if_reset {
            count = 0;
        } else {
            count = count + 1;
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"dmi\"\nreset = \"i_dm_rst\"\n\n[bundle.core]\nbacking = \"reg\"\nports = [\"o_core\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, core, reset, state) = (
        region_base(&map, "dmi"),
        offset_of(&map, "o_core"),
        offset_of(&map, "dut_reset"),
        offset_of(&map, "dut_reset_state"),
    );

    let tb = format!(
        r#"
#[test(dm_reset)]
module dm_reset {{
{BUS}
    var held: logic;

    initial {{
        start();
        clk.next(50);
        wr({base}, 32'hcafe_f00d);
        $assert(rd({base}) == 32'hcafe_f00d);
        $assert(rd({core}) != 0);

        // Hold the DUT in reset: the core count clears, the Debug Module
        // keeps its word.
        wr({reset}, 1);
        held = 0;
        for _i in 0..64 {{
            if rd({state}) == 1 {{
                held = 1;
                break;
            }}
        }}
        $assert(held, "dut_reset_state never rose");
        $assert(rd({core}) == 0, "the core was not reset");
        $assert(rd({base}) == 32'hcafe_f00d, "the Debug Module was reset");
        wr({reset}, 0);
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// An AXI4 master: when run, it writes address 3, then reads address 1 into
/// `o_last`.
const AXI_MASTER_DUT: &str = r#"
module dut_top (
    i_clk : input  clock                                                              ,
    i_rst : input  reset                                                              ,
    i_run : input  logic                                                              ,
    o_last: output logic<32>                                                          ,
    axi   : modport $std::axi4_if::<$std::axi4_pkg::<32, 4, 4, 1, 1, 1, 1, 1>>::master,
) {
    // When run, it writes address 3, then reads address 1 into o_last.
    var phase: logic<3>;

    always_ff {
        if_reset {
            phase        = 0;
            o_last      = 0;
            axi.awvalid = 0;
            axi.wvalid  = 0;
            axi.arvalid = 0;
        } else {
            case phase {
                0: if i_run {
                    axi.awvalid = 1;
                    axi.wvalid  = 1;
                    phase        = 1;
                }
                1: if axi.awready {
                    axi.awvalid = 0;
                    phase        = 2;
                }
                2: if axi.wready {
                    axi.wvalid = 0;
                    phase       = 3;
                }
                3: if axi.bvalid {
                    axi.arvalid = 1;
                    phase        = 4;
                }
                4: if axi.arready {
                    axi.arvalid = 0;
                    phase        = 5;
                }
                5: if axi.rvalid {
                    o_last = axi.rdata;
                    phase   = 6;
                }
                default: {}
            }
        }
    }

    assign axi.awaddr   = 32'h0000_000c;
    assign axi.awsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
    assign axi.awburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
    assign axi.awcache  = 0;
    assign axi.awprot   = 0;
    assign axi.awid     = 0;
    assign axi.awlen    = 0;
    assign axi.awlock   = 0;
    assign axi.awqos    = 0;
    assign axi.awregion = 0;
    assign axi.awuser   = 0;
    assign axi.wlast    = 1;
    assign axi.wdata    = 32'hbeef_0003;
    assign axi.wstrb    = 4'hf;
    assign axi.wuser    = 0;
    assign axi.bready   = 1;
    assign axi.araddr   = 32'h0000_0004;
    assign axi.arsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
    assign axi.arburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
    assign axi.arcache  = 0;
    assign axi.arprot   = 0;
    assign axi.arid     = 0;
    assign axi.arlen    = 0;
    assign axi.arlock   = 0;
    assign axi.arqos    = 0;
    assign axi.arregion = 0;
    assign axi.aruser   = 0;
    assign axi.rready   = 1;
}
"#;

/// A DUT AXI4 master is terminated by FPGA memory. The host reaches the same
/// memory through an arbiter. With `backing = "dram"`, the shape stays and a
/// controller sits below it.
///
/// Two checks: AXI4 is really connected, and the DUT and the host see the
/// same memory. Without the second, the stand-in is useless for data.
#[test]
fn an_axi4_master_shares_its_memory_with_the_host() {
    let dut = AXI_MASTER_DUT;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\nports = [\"axi\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, run, last, depth) = (
        region_base(&map, "ddr"),
        offset_of(&map, "i_run"),
        offset_of(&map, "o_last"),
        offset_of(&map, "ddr_depth"),
    );
    assert_eq!(base, 0, "{map:#?}");

    let tb = format!(
        r#"
#[test(axi_mem_region)]
module axi_mem_region {{
{BUS}
    initial {{
        start();

        $assert(rd({depth}) == 64);

        // The DUT reads over AXI4 what the host put at address 1.
        wr({base} + 4, 32'ha5a5_0001);
        $assert(rd({base} + 4) == 32'ha5a5_0001);

        wr({run}, 1);
        clk.next(1);
        wr({run}, 0);
        clk.next(32);

        var seen: logic<32>;
        seen = rd({last});
        $display("o_last = %h", seen);
        $assert(seen == 32'ha5a5_0001);

        // The host reads from the region what the DUT wrote over AXI4.
        $display("mem[3] = %h", rd({base} + 12));
        $assert(rd({base} + 12) == 32'hbeef_0003);

        // The neighbours are not affected.
        $assert(rd({base} + 8) == 0);
        $assert(rd({base} + 4) == 32'ha5a5_0001);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// The stall stage holds the DUT's AXI4 beats back: with `<bundle>_delay`
/// set, the same run takes longer and still moves the same data.
#[test]
fn an_axi4_master_waits_out_the_stall_stage() {
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\nstall = true\nports = [\"axi\"]\n";

    let dir = fixture(manifest, AXI_MASTER_DUT, "");
    let map = offsets(dir.path());
    let (base, run, last, delay, jitter, seed) = (
        region_base(&map, "ddr"),
        offset_of(&map, "i_run"),
        offset_of(&map, "o_last"),
        offset_of(&map, "ddr_delay"),
        offset_of(&map, "ddr_jitter"),
        offset_of(&map, "harness_seed"),
    );

    let tb = format!(
        r#"
#[test(axi_stall_wired)]
module axi_stall_wired {{
{BUS}
    initial {{
        start();

        wr({base} + 4, 32'ha5a5_0001);
        wr({delay}, 200);
        $assert(rd({delay}) == 200);
        wr({jitter}, 0);
        wr({seed}, 7);
        $assert(rd({seed}) == 7);

        wr({run}, 1);
        clk.next(1);
        wr({run}, 0);
        // Without the stage, 32 cycles were enough. Every beat now waits 200.
        clk.next(32);
        $assert(rd({last}) == 0);
        $assert(rd({base} + 12) == 0);

        clk.next(2000);
        var seen: logic<32>;
        seen = rd({last});
        $display("o_last = %h", seen);
        $assert(seen == 32'ha5a5_0001);
        $assert(rd({base} + 12) == 32'hbeef_0003);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// The latency model holds the DUT's AXI4 answers for the cycles the
/// registers say, and counts the beats; the data does not change. The stall
/// stage behind it passes through at 0.
#[test]
fn an_axi4_master_waits_out_the_latency_model() {
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\nstall = true\nmodel = true\nmodel_depth = 8\nports = [\"axi\"]\n";

    let dir = fixture(manifest, AXI_MASTER_DUT, "");
    let map = offsets(dir.path());
    let at = |name: &str| offset_of(&map, name);
    let (base, run, last) = (region_base(&map, "ddr"), at("i_run"), at("o_last"));
    let (rd, wr, rbeats, wbeats) = (
        at("ddr_rd_latency"),
        at("ddr_wr_latency"),
        at("ddr_rd_beats"),
        at("ddr_wr_beats"),
    );

    let tb = format!(
        r#"
#[test(axi_model_wired)]
module axi_model_wired {{
{BUS}
    initial {{
        start();

        wr({base} + 4, 32'ha5a5_0001);
        wr({wr}, 200);
        wr({rd}, 300);
        $assert(rd({rd}) == 300);

        wr({run}, 1);
        clk.next(1);
        wr({run}, 0);
        // The write lands at once; its answer waits 200 cycles, and the read
        // is issued only after it.
        clk.next(150);
        $assert(rd({base} + 12) == 32'hbeef_0003);
        $assert(rd({wbeats}) == 1 && rd({rbeats}) == 0);
        clk.next(250);
        $assert(rd({last}) == 0);

        clk.next(400);
        var seen: logic<32>;
        seen = rd({last});
        $display("o_last = %h, beats %0d read %0d written", seen, rd({rbeats}), rd({wbeats}));
        $assert(seen == 32'ha5a5_0001);
        $assert(rd({rbeats}) == 1);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// With `dut_base` on an AXI4 memory, the DUT uses its own addresses, and
/// what falls outside gets DECERR instead of a wrapped address inside.
#[test]
fn an_axi4_memory_with_a_dut_base_refuses_what_is_outside() {
    let dut = r#"
module dut_top (
    i_clk  : input  clock                                                              ,
    i_rst  : input  reset                                                              ,
    i_run  : input  logic                                                              ,
    i_write: input  logic                                                              ,
    i_addr : input  logic<32>                                                          ,
    o_last : output logic<32>                                                          ,
    o_resp : output logic<2>                                                           ,
    o_done : output logic                                                              ,
    axi    : modport $std::axi4_if::<$std::axi4_pkg::<32, 4, 4, 1, 1, 1, 1, 1>>::master,
) {
    // On a rising i_run: one beat to i_addr, a write of 0xbeef_0003 or a
    // read. The response lands in o_resp, read data in o_last.
    var phase: logic<3>;
    var run_q: logic   ;

    always_ff {
        if_reset {
            phase       = 0;
            run_q       = 0;
            o_last      = 0;
            o_resp      = 0;
            o_done      = 0;
            axi.awvalid = 0;
            axi.wvalid  = 0;
            axi.arvalid = 0;
        } else {
            run_q = i_run;
            case phase {
                0: if i_run && !run_q {
                    o_done = 0;
                    if i_write {
                        axi.awvalid = 1;
                        axi.wvalid  = 1;
                        phase       = 1;
                    } else {
                        axi.arvalid = 1;
                        phase       = 4;
                    }
                }
                1: if axi.awready {
                    axi.awvalid = 0;
                    phase       = 2;
                }
                2: if axi.wready {
                    axi.wvalid = 0;
                    phase      = 3;
                }
                3: if axi.bvalid {
                    o_resp = axi.bresp;
                    o_done = 1;
                    phase  = 0;
                }
                4: if axi.arready {
                    axi.arvalid = 0;
                    phase       = 5;
                }
                5: if axi.rvalid {
                    o_last = axi.rdata;
                    o_resp = axi.rresp;
                    o_done = 1;
                    phase  = 0;
                }
                default: {}
            }
        }
    }

    assign axi.awaddr   = i_addr;
    assign axi.awsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
    assign axi.awburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
    assign axi.awcache  = 0;
    assign axi.awprot   = 0;
    assign axi.awid     = 0;
    assign axi.awlen    = 0;
    assign axi.awlock   = 0;
    assign axi.awqos    = 0;
    assign axi.awregion = 0;
    assign axi.awuser   = 0;
    assign axi.wlast    = 1;
    assign axi.wdata    = 32'hbeef_0003;
    assign axi.wstrb    = 4'hf;
    assign axi.wuser    = 0;
    assign axi.bready   = 1;
    assign axi.araddr   = i_addr;
    assign axi.arsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
    assign axi.arburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
    assign axi.arcache  = 0;
    assign axi.arprot   = 0;
    assign axi.arid     = 0;
    assign axi.arlen    = 0;
    assign axi.arlock   = 0;
    assign axi.arqos    = 0;
    assign axi.arregion = 0;
    assign axi.aruser   = 0;
    assign axi.rready   = 1;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.ctl]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\", \"i_write\", \"i_addr\", \"o_last\", \"o_resp\", \"o_done\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\ndut_base = 0x8000_0000\nports = [\"axi\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    assert_eq!(map["dut_base"]["ddr"], 0x8000_0000_u64, "{map:#}");
    let (base, run, write, addr, last, resp, done, oor) = (
        region_base(&map, "ddr"),
        offset_of(&map, "i_run"),
        offset_of(&map, "i_write"),
        offset_of(&map, "i_addr"),
        offset_of(&map, "o_last"),
        offset_of(&map, "o_resp"),
        offset_of(&map, "o_done"),
        offset_of(&map, "ddr_oor"),
    );

    let tb = format!(
        r#"
#[test(axi_mem_dut_base)]
module axi_mem_dut_base {{
{BUS}
    /// One DUT access, then waits for it.
    function access (
        is_write: input logic    ,
        at      : input logic<32>,
    ) {{
        wr({write}, is_write);
        wr({addr}, at);
        wr({run}, 1);
        wr({run}, 0);
        for _i in 0..64 {{
            if rd({done}) == 1 {{
                break;
            }}
        }}
    }}

    initial {{
        start();

        // The host puts a word at entry 1; the DUT reads it at base + 4.
        wr({base} + 4, 32'ha5a5_0001);
        wr({base} + 0, 32'h1111_0000);
        access(0, 32'h8000_0004);
        $assert(rd({last}) == 32'ha5a5_0001 && rd({resp}) == 0);

        // The DUT writes base + 12; the host finds it at entry 3.
        access(1, 32'h8000_000c);
        $assert(rd({resp}) == 0);
        $assert(rd({base} + 12) == 32'hbeef_0003);
        $assert(rd({oor}) == 0);

        // Below the base: DECERR and 0.
        access(0, 32'h7fff_fffc);
        $display("below: %h resp %d", rd({last}), rd({resp}));
        $assert(rd({last}) == 0 && rd({resp}) == 3);

        // Past the end (64 words). Cut to the memory, it would be entry 0.
        access(1, 32'h8000_0100);
        $assert(rd({resp}) == 3);
        $display("entry 0 after: %h", rd({base}));
        $assert(rd({base}) == 32'h1111_0000);

        $display("refused: %d", rd({oor}));
        $assert(rd({oor}) == 2);
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// The host reaches the same memory while the DUT keeps running.
///
/// Through a backdoor this passes trivially, because the paths are separate.
/// Through an arbiter it does not: a wrong order gives one side's response to
/// the other. Without this test, such a bug shows up only on the board.
#[test]
fn an_axi4_region_answers_while_the_dut_keeps_the_bus_busy() {
    let dut = r#"
module dut_top (
    i_clk  : input  clock                                                             ,
    i_rst  : input  reset                                                             ,
    i_sweep: input  logic                                                             ,
    o_reads: output logic<32>                                                         ,
    o_last : output logic<32>                                                         ,
    axi    : modport $std::axi4_if::<$std::axi4_pkg::<32, 4, 4, 1, 1, 1, 1, 1>>::master,
) {
    // While i_sweep is high, keep reading addresses 0..3.
    var busy : logic   ;
    var sent : logic   ;
    var at   : logic<2>;

    always_comb {
        axi.awvalid  = 0;
        axi.awaddr   = 0;
        axi.awlen    = 0;
        axi.awsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
        axi.awburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
        axi.awcache  = 0;
        axi.awprot   = 0;
        axi.awid     = 0;
        axi.awlock   = 0;
        axi.awqos    = 0;
        axi.awregion = 0;
        axi.awuser   = 0;
        axi.wvalid   = 0;
        axi.wdata    = 0;
        axi.wstrb    = 0;
        axi.wlast    = 1;
        axi.wuser    = 0;
        axi.bready   = 1;

        axi.arvalid  = busy & ~sent;
        axi.araddr   = {28'b0, at, 2'b00};
        axi.arlen    = 0;
        axi.arsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
        axi.arburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
        axi.arcache  = 0;
        axi.arprot   = 0;
        axi.arid     = 0;
        axi.arlock   = 0;
        axi.arqos    = 0;
        axi.arregion = 0;
        axi.aruser   = 0;
        axi.rready   = 1;
    }

    always_ff {
        if_reset {
            busy    = 0;
            sent    = 0;
            at      = 0;
            o_reads = 0;
            o_last  = 0;
        } else {
            if !busy {
                if i_sweep {
                    busy = 1;
                    sent = 0;
                }
            } else {
                if axi.arvalid && axi.arready {
                    sent = 1;
                }
                if axi.rvalid && axi.rready {
                    busy    = 0;
                    at      = at + 1;
                    o_reads = o_reads + 1;
                    o_last  = axi.rdata;
                }
            }
        }
    }
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.ctl]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_sweep\", \"o_reads\", \"o_last\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 16\nports = [\"axi\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, sweep, reads) = (
        region_base(&map, "ddr"),
        offset_of(&map, "i_sweep"),
        offset_of(&map, "o_reads"),
    );

    let tb = format!(
        r#"
#[test(dram_under_load)]
module dram_under_load {{
{BUS}
    initial {{
        start();

        // Put a known pattern.
        for i in 0..4 {{
            wr({base} + i * 4, 32'hc0de_0000 + i);
        }}

        // The host reads the same addresses while the DUT runs.
        wr({sweep}, 1);
        clk.next(16);
        var reads_a: logic<32>;
        reads_a = rd({reads});
        $assert(reads_a >: 0);

        for i in 0..4 {{
            $assert(rd({base} + i * 4) == 32'hc0de_0000 + i);
        }}
        // Writes work too.
        wr({base} + 8, 32'hbeef_0002);
        $assert(rd({base} + 8) == 32'hbeef_0002);

        var reads_b: logic<32>;
        reads_b = rd({reads});
        $display("dut reads: %h -> %h", reads_a, reads_b);
        // The DUT was not stalled. If the host held the bus, this would not grow.
        $assert(reads_b >: reads_a);

        wr({sweep}, 0);
        clk.next(16);
        $assert(rd({base}) == 32'hc0de_0000);

        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}

/// A moving window reaches a memory bigger than the window.
///
/// A 64-entry memory is seen through a 64-byte (16-word) aperture.
/// `<bundle>_base_jtag` selects the page. Each master has its own base, so
/// moving the PCIe base does not change what JTAG sees.
#[test]
fn a_moving_window_reaches_a_memory_bigger_than_the_window() {
    let dut = r#"
module dut_top (
    i_clk       : input  clock    ,
    i_rst       : input  reset    ,
    i_run       : input  logic    ,
    o_imem_addr : output logic<6> ,
    i_imem_rdata: input  logic<32>,
    o_last      : output logic<32>,
) {
    var addr: logic<6>;
    always_ff {
        if_reset {
            addr   = 0;
            o_last = 0;
        } else if i_run {
            addr   = addr + 1;
            o_last = i_imem_rdata;
        }
    }
    assign o_imem_addr = addr;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.last]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_last\"]\n\n[bundle.imem]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram_preload\"\naddressing = \"word\"\ndepth = 64\naccess = \"region\"\naperture = 64\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, page_j, page_p, last) = (
        region_base(&map, "imem"),
        offset_of(&map, "imem_base_jtag"),
        offset_of(&map, "imem_base_pcie"),
        offset_of(&map, "o_last"),
    );
    // Only the aperture is in the window. 64 entries x 4 bytes = 256, but the
    // region takes only 64 bytes.
    let size = map["regions"][0]["size_bytes"].as_u64().unwrap();
    let total = map["regions"][0]["total_bytes"].as_u64().unwrap();
    assert_eq!((size, total), (64, 256), "{map:#?}");

    let tb = format!(
        r#"
#[test(moving_window)]
module moving_window {{
{BUS}
    initial {{
        start();

        // There are 4 pages. Put a different pattern in each.
        for p in 0..4 {{
            wr({page_j}, p);
            for i in 0..16 {{
                wr({base} + i * 4, 32'hpage_0000 + p * 16 + i);
            }}
        }}

        // Go back to each page and read the pattern again.
        for p in 0..4 {{
            wr({page_j}, p);
            for i in 0..16 {{
                $assert(rd({base} + i * 4) == 32'hpage_0000 + p * 16 + i);
            }}
        }}

        // Moving the other master's base does not change this view. With one
        // shared base, a different page would appear here.
        wr({page_j}, 1);
        wr({page_p}, 3);
        $display("after the other master moved: %h", rd({base}));
        $assert(rd({base}) == 32'hpage_0000 + 16);

        // The DUT walks the whole memory, whatever the window shows.
        wr({page_j}, 0);
        clk.next(4);
        $finish();
    }}
}}
"#
    );
    let tb = tb.replace("32'hpage_0000", "32'hc0de_0000");
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
    let _ = last;
}

/// A `dut_reset` in the middle of a burst does not block the host.
///
/// The DUT keeps writing 4-beat bursts with gaps between beats, so the reset
/// almost always hits the middle of a burst. If the fence did not complete the
/// rest, the arbiter would keep the path while it waits for B, and host
/// accesses to the region would stop.
///
/// It does not check that the DUT really resets and runs again; that was
/// checked on the board.
#[test]
fn a_dut_reset_cuts_a_burst_without_blocking_the_host() {
    let dut = r#"
module dut_top (
    i_clk  : input  clock                                                              ,
    i_rst  : input  reset                                                              ,
    o_count: output logic<32>                                                          ,
    axi    : modport $std::axi4_if::<$std::axi4_pkg::<32, 4, 4, 1, 1, 1, 1, 1>>::master,
) {
    var phase: logic<2>;
    var beat : logic<2>;
    var gap  : logic<2>;

    always_ff {
        if_reset {
            phase       = 0;
            beat        = 0;
            gap         = 0;
            o_count     = 0;
            axi.awvalid = 0;
            axi.wvalid  = 0;
        } else {
            case phase {
                0: {
                    axi.awvalid = 1;
                    phase       = 1;
                }
                1: if axi.awready {
                    axi.awvalid = 0;
                    phase       = 2;
                }
                2: if axi.wvalid {
                    if axi.wready {
                        axi.wvalid = 0;
                        gap        = 2;
                        if beat == 3 {
                            beat  = 0;
                            phase = 3;
                        } else {
                            beat += 1;
                        }
                    }
                } else if gap != 0 {
                    gap -= 1;
                } else {
                    axi.wvalid = 1;
                }
                default: if axi.bvalid {
                    o_count += 1;
                    phase   =  0;
                }
            }
        }
    }

    assign axi.awaddr   = 32'h0000_0010;
    assign axi.awsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
    assign axi.awburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
    assign axi.awcache  = 0;
    assign axi.awprot   = 0;
    assign axi.awid     = 0;
    assign axi.awlen    = 3;
    assign axi.awlock   = 0;
    assign axi.awqos    = 0;
    assign axi.awregion = 0;
    assign axi.awuser   = 0;
    assign axi.wlast    = beat == 3;
    assign axi.wdata    = o_count;
    assign axi.wstrb    = 4'hf;
    assign axi.wuser    = 0;
    assign axi.bready   = 1;
    assign axi.araddr   = 0;
    assign axi.arsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
    assign axi.arburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
    assign axi.arcache  = 0;
    assign axi.arprot   = 0;
    assign axi.arid     = 0;
    assign axi.arlen    = 0;
    assign axi.arlock   = 0;
    assign axi.arqos    = 0;
    assign axi.arregion = 0;
    assign axi.aruser   = 0;
    assign axi.arvalid  = 0;
    assign axi.rready   = 1;
}
"#;
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.count]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"o_count\"]\n\n[bundle.ddr]\nbacking = \"bram\"\ndepth = 64\nports = [\"axi\"]\n";

    let dir = fixture(manifest, dut, "");
    let map = offsets(dir.path());
    let (base, count, reset, state) = (
        region_base(&map, "ddr"),
        offset_of(&map, "o_count"),
        offset_of(&map, "dut_reset"),
        offset_of(&map, "dut_reset_state"),
    );

    let tb = format!(
        r#"
#[test(dut_reset)]
module dut_reset {{
{BUS}
    initial {{
        start();
        $assert(rd({state}) == 0, "the DUT is held from the start");

        clk.next(200);
        $assert(rd({count}) != 0, "the DUT never finished a burst");

        // Assert it. After the write, poll until the state changes.
        wr({reset}, 1);
        var held: logic;
        held = 0;
        for _i in 0..64 {{
            if rd({state}) == 1 {{
                held = 1;
                break;
            }}
        }}
        $assert(held, "dut_reset_state never rose");

        // While held, the DUT finishes no burst.
        var seen: logic<32>;
        seen = rd({count});
        clk.next(100);
        $assert(rd({count}) == seen, "the DUT kept writing while held");

        // With the DUT held, the host still reaches the memory. If the rest
        // of the burst were not completed, the arbiter would be blocked here.
        wr({base} + 32, 32'h1234_5678);
        $assert(rd({base} + 32) == 32'h1234_5678, "the host lost the memory");

        // Release it.
        wr({reset}, 0);
        var released: logic;
        released = 0;
        for _i in 0..64 {{
            if rd({state}) == 0 {{
                released = 1;
                break;
            }}
        }}
        $assert(released, "dut_reset_state never fell");
        $finish();
    }}
}}
"#
    );
    write_tb(dir.path(), tb);
    assert!(
        veryl_test(&dir.path().join("hns")),
        "the simulation must pass"
    );
}
