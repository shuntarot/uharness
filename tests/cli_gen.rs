//! End-to-end tests for `gen`.
//!
//! They pin the safety promises more than the content of the output:
//!
//! - nothing is generated that `check` rejects (both share `plan`)
//! - a hand-written file is never overwritten
//! - no generated file is left out of the build
//! - gen can rewrite its own output any number of times

use std::fs;
use std::process::Command;

mod common;

fn fixture(veryl_toml: &str, harness_toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
) {
    always_ff {
        if_reset {
            o_csr_rdata = 0;
        } else {
            o_csr_rdata = i_csr_wdata;
        }
    }
}
"#,
    )
    .unwrap();
    dir
}

/// The fixture's Veryl.toml. It needs the `hns` package, because the output
/// refers to `hns::axil`, `hns::fifo` and `hns::mem`.
fn veryl_toml() -> String {
    format!(
        "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n\n[dependencies]\nhns = {{ path = \"{}/rtl/hns\" }}\n\n[lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n",
        env!("CARGO_MANIFEST_DIR")
    )
}

const HARNESS_TOML: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n";

/// Whether `command` is written as a command. It matches only at the start of a
/// line (after spaces), so a comment that mentions the name does not count.
fn has_command(text: &str, command: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with(command))
}

/// Collapses whitespace. The formatter aligns the output, so tests must not
/// depend on the exact spacing.
fn tight(text: &str) -> String {
    text.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_gen(dir: &tempfile::TempDir, extra: &[&str]) -> std::process::Output {
    let mut args = vec!["gen", "--target", "digilent/arty-a7-35"];
    args.extend_from_slice(extra);
    Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(args)
        .current_dir(dir.path())
        .output()
        .unwrap()
}

#[test]
fn gen_writes_the_register_map_and_can_rewrite_its_own_output() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);

    let first = run_gen(&dir, &[]);
    assert_eq!(first.status.code(), Some(0));
    let regs = dir.path().join("hns").join("regs.json");
    assert!(regs.is_file(), "hns/regs.json should exist");

    // gen can rewrite its own output: the marker lets it pass the overwrite guard.
    let second = run_gen(&dir, &[]);
    assert_eq!(
        second.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );

    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&regs).unwrap()).unwrap();
    assert_eq!(value["marker"], "veryl-harness:generated");
}

/// Without a target nothing can be decided. No default board is used.
#[test]
fn gen_without_a_target_is_rejected() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--json"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "harness::gen::target_required");
}

/// gen never overwrites a hand-written file.
#[test]
fn gen_refuses_to_overwrite_a_file_it_did_not_write() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    fs::create_dir_all(dir.path().join("hns")).unwrap();
    fs::write(
        dir.path().join("hns").join("regs.json"),
        "{ \"mine\": true }\n",
    )
    .unwrap();

    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "harness::gen::would_overwrite");
    // The hand-written content is still there.
    let kept = fs::read_to_string(dir.path().join("hns").join("regs.json")).unwrap();
    assert!(kept.contains("mine"));
}

/// If gen refuses, it writes nothing. It prepares every file before writing
/// any, so a refusal on a late file cannot leave new files next to old ones.
#[test]
fn gen_writes_nothing_when_a_late_file_is_refused() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    // Make the Makefile, which is written late, a hand-written file.
    fs::create_dir_all(dir.path().join("hns/syn")).unwrap();
    fs::write(dir.path().join("hns/syn/Makefile"), "all:\n").unwrap();

    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "harness::gen::would_overwrite");
    for early in ["harness.json", "Veryl.toml", "regs.json", "src/top.veryl"] {
        assert!(
            !dir.path().join("hns").join(early).exists(),
            "{early} was written before the refusal"
        );
    }
}

/// The output is a Veryl project of its own.
///
/// It works even when `sources = ["src"]` does not include the output
/// directory, because the output is not part of the DUT project. Veryl skips
/// a subdirectory that has its own `Veryl.toml`, so output under `src/` does
/// not mix into the DUT build either.
#[test]
fn the_output_is_a_project_of_its_own() {
    let veryl_toml = "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\nsources = [\"src\"]\n\n[dependencies]\nhns = { path = \"HNS\" }\n\n[lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n"
        .replace("HNS", &format!("{}/rtl/hns", env!("CARGO_MANIFEST_DIR")));
    let dir = fixture(&veryl_toml, HARNESS_TOML);

    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let toml = fs::read_to_string(dir.path().join("hns/Veryl.toml")).unwrap();
    // The name is <DUT>_<base name of out-dir>, so it cannot clash with the
    // parts package `hns`.
    assert!(toml.contains("name    = \"fixture_hns\""), "{toml}");
    // `[build]` is copied from the DUT. If it differs, the DUT's SV is emitted
    // with a different reset polarity.
    assert!(toml.contains("reset_type = \"async_low\""), "{toml}");
    // The DUT is a path dependency.
    assert!(toml.contains("fixture = { path = \"..\" }"), "{toml}");
    assert!(toml.contains("hns = {"), "{toml}");
}

/// The output analyses the DUT and its dependencies again, so it needs the
/// limits and the dependency permissions the DUT set. Only what differs from
/// Veryl's default is written.
#[test]
fn the_output_keeps_the_analysis_settings_of_the_dut() {
    let veryl_toml = "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\nevaluate_size_limit = 16777216\n\n[dependencies]\nhns = { path = \"HNS\" }\n\n[lint.portability]\nallow_in_dependencies = [\"initial_assign\", \"multiple_assign\"]\n"
        .replace("HNS", &format!("{}/rtl/hns", env!("CARGO_MANIFEST_DIR")));
    let dir = fixture(&veryl_toml, HARNESS_TOML);

    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let toml = fs::read_to_string(dir.path().join("hns/Veryl.toml")).unwrap();
    assert!(toml.contains("evaluate_size_limit = 16777216"), "{toml}");
    assert!(!toml.contains("evaluate_array_limit"), "{toml}");
    assert!(
        toml.contains(
            "[lint.portability]\nallow_in_dependencies = [\"multiple_assign\", \"initial_assign\"]"
        ),
        "{toml}"
    );
    let metadata = veryl_metadata::Metadata::load(dir.path().join("hns/Veryl.toml")).unwrap();
    assert_eq!(metadata.build.evaluate_size_limit, 16777216);
}

/// The naming rules are copied too: the top project decides the SV names of
/// std and of every dependency, so SV that the DUT's own build emitted only
/// matches the harness build when they agree.
#[test]
fn the_output_keeps_the_naming_rules_of_the_dut() {
    let veryl_toml = "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\nreset_low_suffix = \"_n\"\nclock_posedge_prefix = \"p_\"\nhashed_mangled_name = true\nflatten_array_interface = true\n\n[dependencies]\nhns = { path = \"HNS\" }\n\n[lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n"
        .replace("HNS", &format!("{}/rtl/hns", env!("CARGO_MANIFEST_DIR")));
    let dir = fixture(&veryl_toml, HARNESS_TOML);

    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let metadata = veryl_metadata::Metadata::load(dir.path().join("hns/Veryl.toml")).unwrap();
    assert_eq!(metadata.build.reset_low_suffix.as_deref(), Some("_n"));
    assert_eq!(metadata.build.clock_posedge_prefix.as_deref(), Some("p_"));
    assert_eq!(metadata.build.reset_high_suffix, None);
    assert!(metadata.build.hashed_mangled_name);
    assert!(metadata.build.flatten_array_interface);
}

/// A different out-dir gives a different module name. This lets one DUT keep
/// harnesses for several boards side by side.
#[test]
fn a_different_out_dir_gives_a_different_module_name() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &["--out-dir", "harness_arty"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let synth = fs::read_to_string(dir.path().join("harness_arty/syn/synth.tcl")).unwrap();
    assert!(synth.contains("fixture_harness_arty_top"), "{synth}");
}

/// `make zip` packs what `hio` needs, at the paths `hio` looks in: the map,
/// and the bitstream under `syn/output/` beside it.
#[test]
fn make_zip_packs_the_map_and_the_bitstream_where_hio_looks() {
    let have = |tool: &str| {
        std::process::Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !(have("make") && have("zip") && have("unzip")) {
        eprintln!("skipped: make, zip and unzip are needed");
        return;
    }
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &["--out-dir", "arty"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let syn = dir.path().join("arty/syn");
    let top = "fixture_arty_top";

    // Nothing to pack before synthesis.
    let early = std::process::Command::new("make")
        .args(["-s", "zip"])
        .current_dir(&syn)
        .output()
        .unwrap();
    assert!(!early.status.success());
    assert!(String::from_utf8_lossy(&early.stdout).contains("run make first"));

    fs::create_dir_all(syn.join("output")).unwrap();
    fs::write(syn.join(format!("output/{top}.bit")), b"bit").unwrap();
    let made = std::process::Command::new("make")
        .args(["-s", "zip"])
        .current_dir(&syn)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );

    let listed = std::process::Command::new("unzip")
        .arg("-Z1")
        .arg(syn.join(format!("output/{top}.zip")))
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&listed.stdout);
    let mut names: Vec<&str> = names.lines().collect();
    names.sort();
    assert_eq!(
        names,
        [
            "arty/regs.json",
            "arty/regs.md",
            &format!("arty/syn/output/{top}.bit"),
        ]
    );
}

/// An out-dir name that is not a Veryl identifier is refused. Otherwise Veryl
/// fails to read the generated `Veryl.toml`, which is hard to understand.
#[test]
fn an_out_dir_that_cannot_be_a_project_name_is_refused() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &["--out-dir", "1-bad", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "harness::plan::bad_out_dir");
}

/// `gen` rejects what `check` rejects (they share the resolution).
#[test]
fn gen_does_not_generate_what_check_would_reject() {
    let dir = fixture(
        &veryl_toml(),
        // No clock frequency.
        "[dut]\nmodule = \"dut_top\"\n\n[bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );

    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "harness::clock::missing_frequency");
    assert!(
        !dir.path().join("hns").exists(),
        "nothing should be written"
    );
}

/// The generated Veryl passes the analyzer.
///
/// It goes through the same path as `veryl build` (`dut::analyze`), so a CDC
/// that is not marked `unsafe (cdc)` fails here too.
#[test]
fn the_generated_veryl_passes_the_analyzer() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.path().join("hns/src/clk.veryl").is_file());
    assert!(dir.path().join("hns/syn/mmcm.tcl").is_file());

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// The clock module declares only the crossings it intends.
#[test]
fn the_generated_clock_module_declares_its_crossings() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    run_gen(&dir, &[]);

    let text = fs::read_to_string(dir.path().join("hns/src/clk.veryl")).unwrap();
    // Three places: the MMCM instance and the harness and DUT reset synchronizers.
    assert_eq!(text.matches("unsafe (cdc)").count(), 3, "{text}");

    let tcl = fs::read_to_string(dir.path().join("hns/syn/mmcm.tcl")).unwrap();
    assert!(tcl.contains("CONFIG.CLKOUT1_REQUESTED_OUT_FREQ {200.000}"));
    // No M/D/O values: Vivado solves them.
    assert!(!tcl.contains("CLKFBOUT_MULT"));
}

/// The RTL and the host map come from the same IR.
///
/// The offsets in `regs.json` must match the word numbers the generated CSR
/// decodes. If they differ, the host accesses a different register than the
/// RTL has there.
#[test]
fn the_csr_decodes_the_offsets_the_register_map_publishes() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &[]);
    assert_eq!(output.status.code(), Some(0));

    let regs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let csr = fs::read_to_string(dir.path().join("hns/src/csr.veryl")).unwrap();

    for register in regs["registers"].as_array().unwrap() {
        let word = register["offset"].as_u64().unwrap() / 4;
        let name = register["name"].as_str().unwrap();
        // The read case has that word number.
        assert!(
            tight(&csr)
                .lines()
                .any(|line| line.starts_with(&format!("{word} :"))),
            "word {word} ({name}) is not decoded:\n{csr}"
        );
    }

    // Constant registers have the same values in the RTL.
    let magic = regs["magic"].as_u64().unwrap();
    assert!(csr.contains(&format!("{magic:08x}")), "{csr}");
    let hash = regs["map_hash"].as_u64().unwrap();
    assert!(csr.contains(&format!("{hash:08x}")), "{csr}");
}

/// `host_mem` is reached only through the transfer-level port. A stream shape
/// is an error, not silently dropped.
#[test]
fn gen_refuses_host_mem_without_the_transfer_roles() {
    let dir = fifo_fixture(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.tx]\ncontract = \"valid_ready\"\nbacking = \"host_mem\"\nports = { valid = \"o_valid\", ready = \"i_ready\", data = \"o_data\" }\n",
    );
    // `host_mem` needs PCIe.
    let target = "xilinx/vcu118";

    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", target, "--transport", "pcie", "--json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"],
        "harness::plan::host_mem_needs_transfer_roles"
    );
    // The help shows the roles to name.
    let help = value["error"]["help"].as_str().unwrap();
    assert!(help.contains("rd_cmd_valid"), "{help}");

    // `check --target` refuses it for the same reason, so `check` does not
    // pass what `gen` then refuses.
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["check", "--json", "--target", target, "--transport", "pcie"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"],
        "harness::plan::host_mem_needs_transfer_roles"
    );
}

/// A DUT with a transfer-level read and write port, for `host_mem`. It has
/// a byte strobe only when the bundle names one.
fn host_mem_fixture(bundle: &str) -> tempfile::TempDir {
    let dir = dram_fixture();
    let mut source = String::from(
        r#"
module dut_top (
    i_clk     : input  clock    ,
    i_rst     : input  reset    ,
    o_rc_valid: output logic    ,
    i_rc_ready: input  logic    ,
    o_rc_addr : output logic<64>,
    o_rc_size : output logic<32>,
    i_r_valid : input  logic    ,
    o_r_ready : output logic    ,
    i_r_data  : input  logic<64>,
    i_r_last  : input  logic    ,
    i_r_error : input  logic    ,
    o_wc_valid: output logic    ,
    i_wc_ready: input  logic    ,
    o_wc_addr : output logic<64>,
    o_wc_size : output logic<32>,
    o_w_valid : output logic    ,
    i_w_ready : input  logic    ,
    o_w_data  : output logic<64>,
    o_w_strb  : output logic<8> ,
    o_w_last  : output logic    ,
    i_w_done  : input  logic    ,
    i_w_error : input  logic    ,
) {
    assign o_rc_valid = 0;
    assign o_rc_addr  = 0;
    assign o_rc_size  = 0;
    assign o_r_ready  = 1;
    assign o_wc_valid = 0;
    assign o_wc_addr  = 0;
    assign o_wc_size  = 0;
    assign o_w_valid  = 0;
    assign o_w_data   = 0;
    assign o_w_strb   = 0;
    assign o_w_last   = 0;
}
"#,
    );
    if !bundle.contains("o_w_strb") {
        source = source
            .replace("    o_w_strb  : output logic<8> ,\n", "")
            .replace("    assign o_w_strb   = 0;\n", "");
    }
    fs::write(dir.path().join("src").join("fixture.veryl"), source).unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        format!("{HOST_MEM_HEAD}{bundle}"),
    )
    .unwrap();
    dir
}

const HOST_MEM_HEAD: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"host_mem\"\n";

const HOST_MEM_PORTS: &str = "ports = { rd_cmd_valid = \"o_rc_valid\", rd_cmd_ready = \"i_rc_ready\", rd_cmd_addr = \"o_rc_addr\", rd_cmd_size = \"o_rc_size\", rd_valid = \"i_r_valid\", rd_ready = \"o_r_ready\", rd_data = \"i_r_data\", rd_last = \"i_r_last\", rd_error = \"i_r_error\", wr_cmd_valid = \"o_wc_valid\", wr_cmd_ready = \"i_wc_ready\", wr_cmd_addr = \"o_wc_addr\", wr_cmd_size = \"o_wc_size\", wr_valid = \"o_w_valid\", wr_ready = \"i_w_ready\", wr_data = \"o_w_data\", wr_last = \"o_w_last\", wr_done_valid = \"i_w_done\", wr_done_error = \"i_w_error\" }\n";

fn gen_host_mem(dir: &tempfile::TempDir) -> (Option<i32>, serde_json::Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args([
            "gen",
            "--target",
            "xilinx/vcu118",
            "--transport",
            "pcie",
            "--json",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    (
        output.status.code(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

/// `host_mem` puts `hns::hostmem` behind the port, and the PCIe DMA engine
/// behind that. The host's registers are the buffer address and the switch;
/// the gate of `dram`'s DMA is not there, because the DUT issues the
/// descriptors. `hns_sim` has no PCIe, so it keeps the port switched off.
#[test]
fn host_mem_reaches_host_memory_through_the_dma_engine() {
    let dir = host_mem_fixture(&format!(
        "aperture = \"2M\"\nstall = true\n{HOST_MEM_PORTS}"
    ));
    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(0), "{value}");

    let squash = |text: String| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let top = squash(fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    for want in [
        "instu_hostmem_mem:hns::hostmem::<$std::axi4_pkg::<",
        "APERTURE:64'h200000,",
        "i_base:t_mem_host_base,",
        "i_on:t_mem_host_on,",
        // The DUT meets the stall stage first; `hns::hostmem` sits behind it.
        "instu_delay_mem:hns::delay#(",
        "i_d_rd_cmd_valid:w_o_rc_valid,",
        "o_d_wr_done_error:w_i_w_error,",
        "i_rd_cmd_valid:h_mem_rd_cmd_valid,",
        "o_wr_done_error:h_mem_wr_done_error,",
        "instu_dma_wr:hns::dma_wr::<",
        "i_desc_valid:hm_mem_wr_valid,",
        "i_desc_valid:hm_mem_rd_valid,",
        "m_axi:haxi_mem,",
    ] {
        assert!(top.contains(want), "{want} missing:\n{top}");
    }
    assert!(!top.contains("hns::dma_gate"), "{top}");
    assert!(!top.contains("hns::hmem"), "{top}");

    let sim = squash(fs::read_to_string(dir.path().join("hns/src/sim.veryl")).unwrap());
    assert!(sim.contains("i_on:1'b0,"), "{sim}");
    assert!(!sim.contains("hns::dma_wr"), "{sim}");

    let regs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let names: Vec<&str> = regs["registers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    for want in [
        "mem_base",
        "mem_on",
        "mem_aperture",
        "mem_oor",
        "mem_failed",
        "dma_mps_limit",
        "dma_rc_cor",
    ] {
        assert!(names.contains(&want), "{want} missing: {names:?}");
    }
    for unwanted in ["dma_go", "dma_base", "mem_maddr"] {
        assert!(!names.contains(&unwanted), "{unwanted} placed: {names:?}");
    }
    let aperture = regs["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "mem_aperture")
        .unwrap();
    assert_eq!(aperture["value"], 0x20_0000);
}

/// A byte strobe on the transfer level reaches `hns::hostmem`, which stores
/// only the strobed bytes.
#[test]
fn host_mem_carries_a_byte_strobe() {
    let dir = host_mem_fixture(&format!(
        "aperture = \"2M\"\nstall = true\n{}",
        HOST_MEM_PORTS.replace("wr_last", "wr_strb = \"o_w_strb\", wr_last")
    ));
    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(0), "{value}");
    let top: String = fs::read_to_string(dir.path().join("hns/src/top.veryl"))
        .unwrap()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(top.contains("HAS_STRB:true,"), "{top}");
    assert!(top.contains("i_d_wr_strb:w_o_w_strb,"), "{top}");
    assert!(top.contains("i_wr_strb:h_mem_wr_strb,"), "{top}");
}

/// Without `stall = true` there is no stall stage: `hns::hostmem` meets the
/// DUT's wires directly, and no stall register is placed.
#[test]
fn host_mem_has_no_stall_stage_by_default() {
    let dir = host_mem_fixture(&format!("aperture = \"2M\"\n{HOST_MEM_PORTS}"));
    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(0), "{value}");
    let top: String = fs::read_to_string(dir.path().join("hns/src/top.veryl"))
        .unwrap()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(top.contains("i_rd_cmd_valid:w_o_rc_valid,"), "{top}");
    assert!(!top.contains("hns::delay"), "{top}");
    let regs = fs::read_to_string(dir.path().join("hns/regs.json")).unwrap();
    assert!(!regs.contains("mem_delay"), "{regs}");
    assert!(!regs.contains("harness_seed"), "{regs}");
}

/// A DUT whose memory port is an AXI4 master, on `host_mem`. It depends on
/// the `hns` in this tree, so the harness checks against the parts here.
fn host_mem_axi_fixture(extra: &str) -> tempfile::TempDir {
    let dir = dram_fixture();
    fs::write(
        dir.path().join("Veryl.toml"),
        format!(
            "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n\n[dependencies]\nhns = {{ path = \"{}/rtl/hns\" }}\n\n[lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n",
            env!("CARGO_MANIFEST_DIR")
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    mem  : modport $std::axi4_if::<$std::axi4_pkg::<28, 4, 8, 1, 1, 1, 1, 1>>::master,
) {
    always_comb {
        mem.awvalid  = 0;
        mem.awaddr   = 0;
        mem.awsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
        mem.awburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
        mem.awcache  = 0;
        mem.awprot   = 0;
        mem.awid     = 0;
        mem.awlen    = 0;
        mem.awlock   = 0;
        mem.awqos    = 0;
        mem.awregion = 0;
        mem.awuser   = 0;
        mem.wvalid   = 0;
        mem.wlast    = 0;
        mem.wdata    = 0;
        mem.wstrb    = 0;
        mem.wuser    = 0;
        mem.bready   = 1;
        mem.arvalid  = 0;
        mem.araddr   = 0;
        mem.arsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;
        mem.arburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;
        mem.arcache  = 0;
        mem.arprot   = 0;
        mem.arid     = 0;
        mem.arlen    = 0;
        mem.arlock   = 0;
        mem.arqos    = 0;
        mem.arregion = 0;
        mem.aruser   = 0;
        mem.rready   = 1;
    }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        format!("{HOST_MEM_HEAD}aperture = \"2M\"\nports = [\"mem\"]\n{extra}"),
    )
    .unwrap();
    dir
}

/// An AXI4 master reaches host memory through `hns::axi2xfer`, behind the
/// reset fence. The memory is the same `hns::hostmem`, so the registers are
/// the same, plus the count of bursts it cannot serve. Both tops check.
#[test]
fn host_mem_takes_an_axi4_master() {
    let dir = host_mem_axi_fixture("");
    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(0), "{value}");
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the AXI4 host_mem harness does not check:\n{why}");
    }

    let squash = |text: String| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let top = squash(fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    for want in [
        "mem:axi_mem,",
        "instu_fence_mem:hns::axi_fence::<",
        "s_axi:axi_mem,",
        "instu_axi2xfer_mem:hns::axi2xfer::<",
        "s_axi:faxi_mem,",
        "o_refused:t_mem_refused,",
        "HAS_STRB:true,",
        "i_rd_cmd_valid:hx_mem_rd_cmd_valid,",
        "i_wr_strb:hx_mem_wr_strb,",
        "fence_closed_mem",
    ] {
        assert!(top.contains(want), "{want} missing:\n{top}");
    }
    assert!(!top.contains("hns::axi_range"), "{top}");
    assert!(!top.contains("hns::axi_mem"), "{top}");

    let regs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let names: Vec<&str> = regs["registers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    for want in [
        "mem_base",
        "mem_on",
        "mem_aperture",
        "mem_oor",
        "mem_refused",
    ] {
        assert!(names.contains(&want), "{want} missing: {names:?}");
    }
}

/// With `dut_base`, `hns::axi_range` takes the base off first and answers
/// what is outside with DECERR. Its count joins the port's.
#[test]
fn host_mem_on_axi4_starts_at_its_dut_base() {
    let dir = host_mem_axi_fixture("dut_base = 0x800_0000\n");
    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(0), "{value}");
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the AXI4 host_mem harness does not check:\n{why}");
    }
    let top: String = fs::read_to_string(dir.path().join("hns/src/top.veryl"))
        .unwrap()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    for want in [
        "instu_range_mem:hns::axi_range::<",
        "BASE:64'h8000000,",
        "SPAN:64'h200000,",
        "o_oor:hx_mem_range_oor,",
        "s_axi:raxi_mem,",
    ] {
        assert!(top.contains(want), "{want} missing:\n{top}");
    }

    // Past the 28-bit address of the port: the DUT could not reach the end.
    let dir = host_mem_axi_fixture("dut_base = 0xfff_f000\n");
    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(1), "{value}");
    assert_eq!(
        value["error"]["code"],
        "harness::terminator::dut_base_past_address"
    );
}

/// What `host_mem` cannot serve is refused at generation, with the fix.
#[test]
fn host_mem_refuses_what_it_cannot_serve() {
    for (bundle, code, help) in [
        (
            HOST_MEM_PORTS.to_string(),
            "harness::terminator::host_mem_needs_aperture",
            "aperture = \"2M\"",
        ),
        (
            format!("aperture = 1000\n{HOST_MEM_PORTS}"),
            "harness::terminator::host_mem_aperture_not_pages",
            "aperture = 4096",
        ),
        (
            format!("aperture = 4096\ndut_base = 0x1000\n{HOST_MEM_PORTS}"),
            "harness::terminator::key_not_applicable",
            "`aperture`",
        ),
    ] {
        let dir = host_mem_fixture(&bundle);
        let (code_got, value) = gen_host_mem(&dir);
        assert_eq!(code_got, Some(1), "{value}");
        assert_eq!(value["error"]["code"], code, "{value}");
        let text = value["error"]["help"].as_str().unwrap();
        assert!(text.contains(help), "{text}");
    }
}

/// `dram` and `host_mem` together share the one DMA engine through
/// `hns::dma_share`: the gate of `dram` is client a, `hns::hostmem` client b,
/// and the engine's AXI reaches the DRAM path or the page buffers.
#[test]
fn dram_and_host_mem_share_the_dma_engine() {
    let dir = host_mem_fixture(&format!("aperture = \"2M\"\n{HOST_MEM_PORTS}"));
    fs::write(
        dir.path().join("Veryl.toml"),
        format!(
            "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n\n[dependencies]\nhns = {{ path = \"{}/rtl/hns\" }}\n\n[lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n",
            env!("CARGO_MANIFEST_DIR")
        ),
    )
    .unwrap();
    let source = fs::read_to_string(dir.path().join("src/fixture.veryl")).unwrap();
    let source = source
        .replace(
            "    i_rst     : input  reset    ,\n",
            "    i_rst     : input  reset    ,\n    mem       : modport $std::axi4_if::<$std::axi4_pkg::<28, 4, 8, 1, 1, 1, 1, 1>>::master,\n",
        )
        .replace(
            "    assign o_rc_valid = 0;\n",
            "    always_comb {\n        mem.awvalid  = 0;\n        mem.awaddr   = 0;\n        mem.awsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;\n        mem.awburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;\n        mem.awcache  = 0;\n        mem.awprot   = 0;\n        mem.awid     = 0;\n        mem.awlen    = 0;\n        mem.awlock   = 0;\n        mem.awqos    = 0;\n        mem.awregion = 0;\n        mem.awuser   = 0;\n        mem.wvalid   = 0;\n        mem.wlast    = 0;\n        mem.wdata    = 0;\n        mem.wstrb    = 0;\n        mem.wuser    = 0;\n        mem.bready   = 1;\n        mem.arvalid  = 0;\n        mem.araddr   = 0;\n        mem.arsize   = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_4;\n        mem.arburst  = $std::axi4_config::axburst_variants::INCREMENTING_BURST;\n        mem.arcache  = 0;\n        mem.arprot   = 0;\n        mem.arid     = 0;\n        mem.arlen    = 0;\n        mem.arlock   = 0;\n        mem.arqos    = 0;\n        mem.arregion = 0;\n        mem.aruser   = 0;\n        mem.rready   = 1;\n    }\n    assign o_rc_valid = 0;\n",
        );
    fs::write(dir.path().join("src/fixture.veryl"), source).unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        format!(
            "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"dram\"\ndepth = \"64M\"\naperture = 256\nports = [\"mem\"]\n\n[bundle.hmem]\nbacking = \"host_mem\"\naperture = \"2M\"\n{HOST_MEM_PORTS}"
        ),
    )
    .unwrap();

    let (code, value) = gen_host_mem(&dir);
    assert_eq!(code, Some(0), "{value}");
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the shared DMA harness does not check:\n{why}");
    }

    let squash = |text: String| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let top = squash(fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    for want in [
        "instu_dma_gate:hns::dma_gate",
        "instu_hostmem_hmem:hns::hostmem::<",
        "instu_dma_share:hns::dma_share::<",
        "i_a_rd_valid:dma_rd_valid,",
        "i_b_wr_valid:hm_hmem_wr_valid,",
        "s_axi:eaxi_dma,",
        "m_a:qaxi_mem,",
        "m_b:haxi_hmem,",
        "i_desc_valid:ds_wr_valid,",
        "i_desc_valid:ds_rd_valid,",
    ] {
        assert!(top.contains(want), "{want} missing:\n{top}");
    }
    // One pair of engines, not two.
    assert_eq!(top.matches("hns::dma_wr::<").count(), 1, "{top}");
    assert_eq!(top.matches("hns::dma_rd::<").count(), 1, "{top}");

    let regs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let names: Vec<&str> = regs["registers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    for want in ["dma_go", "dma_base", "hmem_base", "hmem_on"] {
        assert!(names.contains(&want), "{want} missing: {names:?}");
    }
}

/// A DUT with an output stream (for host_poll_fifo tests).
fn fifo_fixture(harness_toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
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
"#,
    )
    .unwrap();
    dir
}

const FIFO_HARNESS_TOML: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.tx]\ncontract = \"valid_ready\"\nbacking = \"host_poll_fifo\"\ndepth = 16\nports = { valid = \"o_valid\", ready = \"i_ready\", data = \"o_data\" }\n";

/// `host_poll_fifo` becomes a FIFO and its registers.
///
/// The contract can return `ready`, so nothing is lost and there is no drop
/// counter.
#[test]
fn a_host_poll_fifo_becomes_a_fifo_and_its_registers() {
    let dir = fifo_fixture(FIFO_HARNESS_TOML);
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let registers = map["registers"].as_array().unwrap();
    let named = |name: &str| {
        registers
            .iter()
            .find(|register| register["name"] == name)
            .unwrap_or_else(|| panic!("{name} is missing from {registers:#?}"))
    };

    // Reading the data does not pop it. Pop is a separate register, so a
    // dump does not change the queue.
    assert_eq!(named("tx_data")["access"], "ro");
    assert_eq!(named("tx_data")["width"], 8);
    assert_eq!(named("tx_data")["role"], "data");
    assert_eq!(named("tx_level")["width"], 5); // $clog2(16) + 1
    // The depth can be read on the board, which also shows whether the
    // default was used.
    assert_eq!(named("tx_depth")["value"], 16);
    assert_eq!(named("tx_pop")["access"], "rw");
    assert_eq!(named("tx_pop")["self_clearing"]["from"], "terminator");
    assert_eq!(named("tx_pop")["self_clearing"]["on"], "tx_level");
    // Nothing can be lost, so there is no counter that is always 0.
    assert!(
        !registers
            .iter()
            .any(|register| register["name"] == "tx_drops"),
        "{registers:#?}"
    );

    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    assert!(top.contains("inst u_fifo_tx: hns::fifo #("), "{top}");
    assert!(top.contains("WIDTH: 8"), "{top}");
    assert!(top.contains("DEPTH: 16"), "{top}");
    // The FIFO drives ready, and it reaches the DUT input.
    assert!(top.contains("assign w_i_ready = t_tx_ready;"), "{top}");

    let csr = tight(&fs::read_to_string(dir.path().join("hns/src/csr.veryl")).unwrap());
    // Pop clears when the FIFO is not empty (one write pops exactly one entry).
    assert!(
        csr.contains("if reg_tx_pop != 0 && (i_tx_level) != 0 {"),
        "{csr}"
    );

    // The generated Veryl compiles.
    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// A contract that cannot stall (`valid_only`) always gets a drop counter.
#[test]
fn a_valid_only_stream_gets_a_drop_counter() {
    let dir = fifo_fixture(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[tie_off]\ni_ready = 1\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n[bundle.tx]\ncontract = \"valid_only\"\nbacking = \"host_poll_fifo\"\nports = { valid = \"o_valid\", data = \"o_data\" }\n",
    );
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let drops = map["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|register| register["name"] == "tx_drops")
        .expect("a lossy termination has to publish what it lost");
    assert_eq!(drops["role"], "drops");
    assert_eq!(drops["width"], 32);

    // With no depth given, the default is used, and it can be read on the board.
    let depth = map["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|register| register["name"] == "tx_depth")
        .unwrap();
    assert_eq!(depth["value"], harness::terminator::DEFAULT_DEPTH);

    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    // Nobody reads ready, so it is left open. Losses are seen in the counter.
    assert!(top.contains("o_ready: _"), "{top}");
    assert!(top.contains("o_drops: t_tx_drops"), "{top}");

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// A DUT with an RVFI port, for `trace`. `o_rvfi_rd_wdata` is narrower than
/// RVFI allows.
fn trace_fixture(harness_toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk          : input  clock    ,
    i_rst          : input  reset    ,
    i_run          : input  logic    ,
    o_rvfi_valid   : output logic    ,
    o_rvfi_pc_rdata: output logic<32>,
    o_rvfi_insn    : output logic<32>,
    o_rvfi_mode    : output logic<2> ,
    o_rvfi_rd_wdata: output logic<16>,
) {
    var pc: logic<32>;
    always_ff {
        if_reset {
            pc = 0;
        } else if i_run {
            pc = pc + 4;
        }
    }
    assign o_rvfi_valid    = i_run;
    assign o_rvfi_pc_rdata = pc;
    assign o_rvfi_insn     = 32'h0000_0013;
    assign o_rvfi_mode     = 2'd3;
    assign o_rvfi_rd_wdata = pc[15:0];
}
"#,
    )
    .unwrap();
    dir
}

const TRACE_HEAD: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.run]\ncontract = \"fixed_latency\"\nlatency = 0\nbacking = \"reg\"\nports = [\"i_run\"]\n\n";

/// `trace`: a ring, its registers, and the record layout in regs.json.
#[test]
fn a_trace_becomes_a_ring_with_its_record_layout() {
    let dir = trace_fixture(&format!(
        "{TRACE_HEAD}[leave_open]\nports = [\"o_rvfi_rd_wdata\"]\n\n[bundle.rvfi]\nbacking = \"trace\"\nformat = \"rvfi\"\ndepth = 512\nports = [\"o_rvfi_valid\", \"o_rvfi_pc_rdata\", \"o_rvfi_insn\", \"o_rvfi_mode\"]\ntrigger = [\"o_rvfi_mode\", \"o_rvfi_pc_rdata\"]\n"
    ));
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let text = fs::read_to_string(dir.path().join("hns/regs.json")).unwrap();
    let map: hns_regs::RegisterMap = hns_regs::RegisterMap::from_json(&text).unwrap();
    let trace = &map.traces[0];
    assert_eq!(trace.name, "rvfi");
    assert_eq!(trace.format.as_deref(), Some("rvfi"));
    let fields: Vec<(&str, usize, usize)> = trace
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.lsb, f.width))
        .collect();
    assert_eq!(
        fields,
        [
            ("cycle", 0, 32),
            ("pc_rdata", 32, 32),
            ("insn", 64, 32),
            ("mode", 96, 2)
        ]
    );
    assert_eq!(trace.record_bits, 98);
    // The trigger fields pack in record order, whatever order `trigger`
    // lists them in, and their "not 0" bits follow.
    let trigger: Vec<(&str, Option<usize>, Option<usize>)> = trace
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.trigger_lsb, f.nonzero_lsb))
        .collect();
    assert_eq!(
        trigger,
        [
            ("cycle", None, None),
            ("pc_rdata", Some(0), Some(34)),
            ("insn", None, None),
            ("mode", Some(32), Some(35))
        ]
    );
    assert_eq!(map.get("rvfi_tmask").unwrap().width, 36);
    assert_eq!(map.get("rvfi_tvalue").unwrap().words, 2);
    // 4 words of record take 4 in the window.
    let region = map.region("rvfi").unwrap();
    assert_eq!(region.kind.as_deref(), Some("trace"));
    assert_eq!((region.entry_bytes, region.depth), (16, 512));
    for (name, role) in [
        ("rvfi_run", "run"),
        ("rvfi_pause", "pause"),
        ("rvfi_arm", "arm"),
        ("rvfi_after", "after"),
        ("rvfi_hit", "hit"),
        ("rvfi_hit_at", "hit_at"),
        ("rvfi_count", "count"),
        ("rvfi_wrapped", "wrapped"),
        ("rvfi_depth", "depth"),
    ] {
        assert_eq!(map.get(name).unwrap().role.as_deref(), Some(role), "{name}");
    }

    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    assert!(top.contains("inst u_trace_rvfi: hns::trace #("), "{top}");
    assert!(top.contains("WIDTH : 66 ,"), "{top}");
    assert!(top.contains("TWIDTH: 36 ,"), "{top}");
    assert!(
        top.contains(
            "i_tdata : {|w_o_rvfi_mode, |w_o_rvfi_pc_rdata, w_o_rvfi_mode, w_o_rvfi_pc_rdata},"
        ),
        "{top}"
    );
    assert!(
        top.contains("i_data : {w_o_rvfi_mode, w_o_rvfi_insn, w_o_rvfi_pc_rdata},"),
        "{top}"
    );

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// An RVFI trace names the port that does not fit, and a trace says how deep
/// it is.
#[test]
fn a_trace_names_what_does_not_fit() {
    let cases = [
        (
            "[bundle.rvfi]\nbacking = \"trace\"\nformat = \"rvfi\"\ndepth = 64\n",
            "harness::terminator::rvfi_width",
            "o_rvfi_rd_wdata",
        ),
        (
            "[leave_open]\nports = [\"o_rvfi_insn\"]\n\n[bundle.rvfi]\nbacking = \"trace\"\nformat = \"rvfi\"\ndepth = 64\nports = [\"o_rvfi_valid\", \"o_rvfi_pc_rdata\", \"o_rvfi_mode\", \"o_rvfi_rd_wdata\"]\n",
            "harness::terminator::rvfi_missing",
            "insn",
        ),
        (
            "[bundle.rvfi]\nbacking = \"trace\"\n",
            "harness::terminator::trace_depth_missing",
            "depth = 1024",
        ),
        (
            "[leave_open]\nports = [\"o_rvfi_rd_wdata\"]\n\n[bundle.rvfi]\nbacking = \"trace\"\ndepth = 64\nports = [\"o_rvfi_valid\", \"o_rvfi_pc_rdata\", \"o_rvfi_insn\", \"o_rvfi_mode\"]\ntrigger = [\"o_rvfi_valid\"]\n",
            "harness::terminator::trigger_not_recorded",
            "o_rvfi_pc_rdata",
        ),
        (
            "[bundle.rvfi]\nbacking = \"host_poll_fifo\"\nformat = \"rvfi\"\nports = [\"o_rvfi_valid\", \"o_rvfi_pc_rdata\"]\n\n[leave_open]\nports = [\"o_rvfi_insn\", \"o_rvfi_mode\", \"o_rvfi_rd_wdata\"]\n",
            "harness::terminator::key_not_applicable",
            "format",
        ),
    ];
    for (bundles, code, said) in cases {
        let dir = trace_fixture(&format!("{TRACE_HEAD}{bundles}"));
        let output = run_gen(&dir, &["--json"]);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{value}");
        assert_eq!(value["error"]["code"], code, "{value}");
        let text = format!("{} {}", value["error"]["message"], value["error"]["help"]);
        assert!(text.contains(said), "{code}: {text}");
    }
}

/// The other direction (host to DUT) is not built. gen must not silently
/// generate something else.
#[test]
fn a_host_poll_fifo_that_feeds_the_dut_is_rejected() {
    let dir = fifo_fixture(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[leave_open]\nports = [\"o_valid\", \"o_data\"]\n\n[bundle.rx]\ncontract = \"valid_only\"\nbacking = \"host_poll_fifo\"\nports = { valid = \"i_run\", data = \"i_ready\" }\n",
    );
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"], "harness::terminator::wrong_direction",
        "{value}"
    );
    // The help says what to use instead.
    assert!(
        value["error"]["help"].as_str().unwrap().contains("reg"),
        "{value}"
    );
}

/// A depth that is not a power of two is an error, not rounded. Otherwise the
/// pointers would wrap early.
#[test]
fn a_depth_that_is_not_a_power_of_two_is_rejected() {
    let dir = fifo_fixture(&FIFO_HARNESS_TOML.replace("depth = 16", "depth = 100"));
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"], "harness::terminator::depth_not_power_of_two",
        "{value}"
    );
    // The help gives the fix (the next power of two).
    assert!(
        value["error"]["help"].as_str().unwrap().contains("128"),
        "{value}"
    );
}

/// The map for humans comes from the same IR as the map for machines.
///
/// It must agree with `regs.json`, and it must state in words the rules that
/// follow from each role (the first thing a driver writer reads).
#[test]
fn the_markdown_map_says_the_same_thing_as_the_json() {
    let dir = mem_fixture(MEM_HARNESS_TOML);
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));

    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let md = fs::read_to_string(dir.path().join("hns/regs.md")).unwrap();

    // The marker, so the next gen can rewrite the file.
    assert!(md.contains("veryl-harness:generated"), "{md}");

    // The hash and the window size match the JSON.
    let hash = json["map_hash"].as_u64().unwrap();
    assert!(md.contains(&format!("0x{hash:08x}")), "{md}");
    assert!(
        md.contains(&format!("{} bytes", json["size_bytes"].as_u64().unwrap())),
        "{md}"
    );

    // The identity header offsets match the JSON (the end of the window).
    for (label, name) in [("magic", "harness_magic"), ("map hash", "harness_map_hash")] {
        let offset = json["registers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .and_then(|r| r["offset"].as_u64())
            .unwrap();
        assert!(offset > 4, "{name} at {offset}");
        let line = md
            .lines()
            .find(|line| line.contains(&format!("| {label} ")))
            .unwrap_or_else(|| panic!("no {label} line in:\n{md}"));
        assert!(
            line.contains(&format!("read at offset 0x{offset:x}")),
            "{line}"
        );
    }

    // Every register is listed at the same offset as in the JSON.
    for register in json["registers"].as_array().unwrap() {
        let name = register["name"].as_str().unwrap();
        let offset = register["offset"].as_u64().unwrap();
        assert!(
            md.contains(&format!("`0x{offset:04x}` | `{name}`")),
            "{name} at 0x{offset:04x} is missing from:\n{md}"
        );
    }

    // Tables are aligned for reading in a terminal with `cat`. Check that all
    // rows of one table have the same length.
    let mut block: Vec<usize> = Vec::new();
    for line in md.lines() {
        if line.starts_with('|') {
            block.push(line.chars().count());
        } else if !block.is_empty() {
            assert!(
                block.iter().all(|width| *width == block[0]),
                "a table is not aligned ({block:?}):\n{md}"
            );
            block.clear();
        }
    }

    // Rules from the roles, which the map alone does not show.
    assert!(
        md.contains("advances by one when a `ram_mdata` entry is committed"),
        "{md}"
    );
    assert!(md.contains("never on a read"), "{md}");
    assert!(md.contains("latency of 1 cycle"), "{md}");
}

/// A DUT with a memory port (for bram tests).
fn mem_fixture(harness_toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock    ,
    i_rst      : input  reset    ,
    o_ram_addr : output logic<10>,
    i_ram_rdata: input  logic<32>,
    o_ram_wdata: output logic<32>,
    o_ram_we   : output logic    ,
) {
    var addr: logic<10>;
    always_ff {
        if_reset {
            addr = 0;
        } else {
            addr = addr + 1;
        }
    }
    assign o_ram_addr  = addr;
    assign o_ram_wdata = 0;
    assign o_ram_we    = 0;
}
"#,
    )
    .unwrap();
    dir
}

/// States the indirect access explicitly. The default is `region`, but the
/// indirect ports are still supported, and this fixture tests them.
const MEM_HARNESS_TOML: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.ram]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"bram\"\naddressing = \"word\"\naccess = \"indirect\"\n";

/// `access = "region"` shows up in the window layout.
///
/// User offsets start at 0. The region takes the low end of the window, and
/// the registers and the identity header sit above it. A region has no
/// `maddr` / `mdata`: each access carries its address, and those registers
/// would add shared state.
#[test]
fn a_region_takes_the_low_end_of_the_window_and_drops_the_indirect_ports() {
    let dir = mem_fixture(&format!(
        "{}access = \"region\"\ndepth = 256\n",
        MEM_HARNESS_TOML.replace("access = \"indirect\"\n", "")
    ));

    // `check` already shows the layout.
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["check", "--target", "digilent/arty-a7-35", "--json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let map = &report["registers"];

    let regions = map["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "{regions:#?}");
    assert_eq!(regions[0]["name"], "ram");
    assert_eq!(regions[0]["window_base"], 0);
    assert_eq!(regions[0]["depth"], 256);
    // 256 entries x 4 bytes. Already a power of two.
    assert_eq!(regions[0]["size_bytes"], 1024);

    let registers = map["registers"].as_array().unwrap();
    let named = |name: &str| registers.iter().find(|r| r["name"] == name);
    // No indirect ports. The `depth` register stays.
    assert!(named("ram_maddr").is_none(), "{registers:#?}");
    assert!(named("ram_mdata").is_none(), "{registers:#?}");
    assert!(named("ram_depth").is_some(), "{registers:#?}");
    // Registers are above the region.
    assert!(
        named("ram_depth").unwrap()["offset"].as_u64().unwrap() >= 1024,
        "{registers:#?}"
    );
    // The identity header is at the end of the window.
    let size = map["size_bytes"].as_u64().unwrap();
    assert_eq!(named("harness_magic").unwrap()["offset"], size - 8);

    // Generation passes and emits the decode.
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    // The region is selected by the upper bits (it is aligned, so a mask is enough).
    assert!(top.contains("assign sel_ram = bus_addr["), "{top}");
    // The address goes to the memory as is. The CSR is selected only outside the region.
    assert!(top.contains("assign t_ram_maddr = bus_addr["), "{top}");
    assert!(top.contains("assign csr_re = bus_re & ~(sel_ram)"), "{top}");
    // `rvalid` is a pulse. If it were held, it would never go low.
    assert!(top.contains("ans_ram = bus_re & sel_ram"), "{top}");
    assert!(
        top.contains("assign bus_rvalid = csr_rvalid | ans_ram"),
        "{top}"
    );
}

/// `bram` becomes a memory and its registers. The depth comes from the address width.
#[test]
fn a_bram_bundle_becomes_a_memory_and_its_window() {
    let dir = mem_fixture(MEM_HARNESS_TOML);
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let registers = map["registers"].as_array().unwrap();
    let named = |name: &str| {
        registers
            .iter()
            .find(|register| register["name"] == name)
            .unwrap_or_else(|| panic!("{name} is missing from {registers:#?}"))
    };

    // Only two registers. The CSR space does not grow with the memory.
    assert_eq!(named("ram_maddr")["access"], "rw");
    assert_eq!(named("ram_maddr")["width"], 10);
    assert_eq!(named("ram_mdata")["access"], "rw");
    assert_eq!(named("ram_mdata")["width"], 32);
    // The depth covers the whole address width (2^10), so no access is out of range.
    assert_eq!(named("ram_depth")["value"], 1024);
    assert!(
        !registers
            .iter()
            .any(|register| register["name"] == "ram_oor"),
        "{registers:#?}"
    );

    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    // Remove whitespace so the check does not depend on alignment.
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(squashed.contains("instu_mem_ram:hns::mem#("), "{top}");
    assert!(squashed.contains("DEPTH:1024"), "{top}");
    assert!(squashed.contains("LATENCY:1"), "{top}");

    let csr = tight(&fs::read_to_string(dir.path().join("hns/src/csr.veryl")).unwrap());
    // A data write advances the address. A read does not.
    assert!(csr.contains("reg_ram_maddr = reg_ram_maddr + 1;"), "{csr}");

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// `dut_base` is subtracted from the DUT address in its own steps, and the
/// host finds it in the map. What would wrap is refused.
#[test]
fn a_dut_base_is_subtracted_only_where_it_cannot_wrap() {
    // A 10-bit word index of 4-byte words: 0x400 bytes is 0x100 words.
    let dir = mem_fixture(&format!(
        "{MEM_HARNESS_TOML}depth = 256\ndut_base = 0x400\n"
    ));
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(squashed.contains("i_addr:w_o_ram_addr-10'h100,"), "{top}");
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    assert_eq!(map["dut_base"]["ram"], 0x400, "{map:#}");
    // An address below the base is out of range, so there is a counter.
    assert!(
        map["registers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "ram_oor"),
        "{map:#}"
    );

    let refused = |extra: &str, code: &str| {
        let dir = mem_fixture(&format!("{MEM_HARNESS_TOML}{extra}"));
        let output = run_gen(&dir, &["--json"]);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{extra}: {value}");
        assert_eq!(value["error"]["code"], code, "{extra}: {value}");
    };
    // Not on a word.
    refused(
        "depth = 256\ndut_base = 0x402\n",
        "harness::terminator::dut_base_not_aligned",
    );
    // The default depth fills the 10-bit address, so any base pushes the top
    // of the memory past it.
    refused(
        "dut_base = 0x400\n",
        "harness::terminator::dut_base_past_address",
    );
}

/// A DUT with a Debug Module's DMI. `addr` is the `paddr` width, and `extra`
/// is added to the port list.
fn dmi_fixture(harness_toml: &str, addr: u32, extra: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        format!(
            r#"
module dut_top (
    i_clk        : input  clock       ,
    i_rst        : input  reset       ,
    i_dmi_psel   : input  logic       ,
    i_dmi_penable: input  logic       ,
    i_dmi_pwrite : input  logic       ,
    i_dmi_paddr  : input  logic<{addr}>,
    i_dmi_pwdata : input  logic<32>   ,
    o_dmi_prdata : output logic<32>   ,
    {extra}
) {{
    assign o_dmi_prdata = {{i_dmi_pwdata[31:1], i_dmi_psel & i_dmi_penable & i_dmi_pwrite}};
}}
"#
        ),
    )
    .unwrap();
    dir
}

const DMI_HARNESS_TOML: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"dmi\"\n";

/// `dmi` finds the APB ports by name, drives them from `hns::apb_host`, and
/// marks the region so that `hio cpu` can find it. A slave without `pready`
/// answers in the access phase.
#[test]
fn a_dmi_becomes_an_apb_master_in_a_region_of_its_own() {
    let dir = dmi_fixture(DMI_HARNESS_TOML, 9, "");
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        squashed.contains("instu_apb_dmi:hns::apb_host#(ADDR_BITS:9,)"),
        "{top}"
    );
    assert!(squashed.contains("i_pready:1'b1,"), "{top}");
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let region = &map["regions"][0];
    assert_eq!(region["name"], "dmi", "{map:#}");
    assert_eq!(region["kind"], "dmi", "{map:#}");
    assert_eq!(region["size_bytes"], 512, "{map:#}");
    // Without `reset` the Debug Module is on the DUT reset.
    assert!(squashed.contains("i_rst:drst_"), "{top}");

    // With it, that port takes the harness reset.
    let dir = dmi_fixture(&format!("{DMI_HARNESS_TOML}reset = \"i_rst\"\n"), 9, "");
    let output = run_gen(&dir, &[]);
    assert_eq!(output.status.code(), Some(0));
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(squashed.contains("i_rst:rst_"), "{top}");
    // A DUT reset does not reach it, so its transfers are never held.
    assert!(squashed.contains("i_hold:1'b0,"), "{top}");
}

/// The `checkpoint` table of a `dmi` bundle reaches regs.json as the host
/// reads it, and leaves the map hash alone: it describes the core, so a
/// bitstream built without it still matches.
#[test]
fn a_dmi_checkpoint_table_reaches_regs_json() {
    let with = format!(
        "{DMI_HARNESS_TOML}\n[bundle.dmi.checkpoint]\nflush = [0xfc000073]\ncsrs = [0x7c0]\n\n\
         [[bundle.dmi.checkpoint.mmio]]\nname = \"mtime\"\naddr = 0x0200bff8\nwidth = 64\n\n\
         [[bundle.dmi.checkpoint.region]]\nname = \"dtim\"\naddr = 0x40000000\nsize = \"4K\"\n"
    );
    let read = |harness: &str| {
        let dir = dmi_fixture(harness, 9, "");
        let output = run_gen(&dir, &[]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = fs::read_to_string(dir.path().join("hns/regs.json")).unwrap();
        hns_regs::RegisterMap::from_json(&text).unwrap()
    };
    let map = read(&with);
    let c = &map.checkpoint["dmi"];
    assert_eq!(c.flush, [0xfc00_0073]);
    assert_eq!(c.csrs, [0x7c0]);
    assert_eq!(c.mmio[0].name, "mtime");
    assert_eq!((c.mmio[0].addr, c.mmio[0].width), (0x0200_bff8, 64));
    assert_eq!((c.region[0].addr, c.region[0].size), (0x4000_0000, 4096));
    assert_eq!(map.map_hash, read(DMI_HARNESS_TOML).map_hash);
    assert!(read(DMI_HARNESS_TOML).checkpoint.is_empty());
}

/// What `dmi` refuses, each with its own code.
#[test]
fn a_dmi_that_is_not_a_whole_apb_slave_is_refused() {
    let refused = |harness: &str, addr: u32, extra: &str, code: &str| {
        let dir = dmi_fixture(harness, addr, extra);
        let output = run_gen(&dir, &["--json"]);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{extra}: {value}");
        assert_eq!(value["error"]["code"], code, "{extra}: {value}");
    };
    // `paddr` cannot reach the last Debug Module register.
    refused(
        DMI_HARNESS_TOML,
        8,
        "",
        "harness::terminator::dmi_address_width",
    );
    // `pslverr` is not taken.
    refused(
        DMI_HARNESS_TOML,
        9,
        "o_dmi_pslverr: output logic,",
        "harness::terminator::dmi_stray_port",
    );
    // `pready` the DUT receives.
    refused(
        DMI_HARNESS_TOML,
        9,
        "i_dmi_pready: input logic,",
        "harness::terminator::wrong_direction",
    );
    // An APB role on another backing.
    refused(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"reg\"\nports = { psel = \"i_dmi_psel\", penable = \"i_dmi_penable\", pwrite = \"i_dmi_pwrite\", paddr = \"i_dmi_paddr\", pwdata = \"i_dmi_pwdata\", prdata = \"o_dmi_prdata\" }\n",
        9,
        "",
        "harness::contract::apb_role_on_other",
    );
    // A missing role, named in `ports`.
    refused(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"dmi\"\nports = [\"i_dmi_psel\", \"i_dmi_penable\", \"i_dmi_paddr\", \"i_dmi_pwdata\", \"o_dmi_prdata\"]\n\n[tie_off]\ni_dmi_pwrite = 0\n",
        9,
        "",
        "harness::contract::apb_incomplete",
    );
    // `reset` names a port that is not a reset.
    refused(
        &format!("{DMI_HARNESS_TOML}reset = \"i_dmi_psel\"\n"),
        9,
        "",
        "harness::terminator::dmi_reset_port",
    );
    // `reset` is for `dmi` only.
    refused(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"reg\"\nreset = \"i_rst\"\n",
        9,
        "",
        "harness::terminator::key_not_applicable",
    );
}

const APB_SLAVE_HARNESS_TOML: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.dmi]\nbacking = \"slave\"\n";

/// A `slave` with APB roles becomes an APB slave: the same `hns::apb_host`
/// as `dmi`, a plain DUT region, and `<bundle>_slverr` when it has `pslverr`.
#[test]
fn a_slave_with_apb_roles_is_driven_as_an_apb_slave() {
    let dir = dmi_fixture(
        APB_SLAVE_HARNESS_TOML,
        4,
        "o_dmi_pready: output logic, o_dmi_pslverr: output logic,",
    );
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        squashed.contains("instu_apb_dmi:hns::apb_host#(ADDR_BITS:4,)"),
        "{top}"
    );
    assert!(squashed.contains("i_pslverr:w_o_dmi_pslverr,"), "{top}");
    // While the DUT is reset, nothing waits for the slave.
    assert!(squashed.contains("i_hold:dut_fence,"), "{top}");
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    assert_eq!(map["regions"][0]["kind"], "dut", "{map:#}");
    assert!(
        map["registers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "dmi_slverr"),
        "{map:#}"
    );
}

/// What an APB `slave` refuses, each with its own code.
#[test]
fn an_apb_slave_that_does_not_fit_is_refused() {
    let refused = |harness: &str, addr: u32, extra: &str, code: &str| {
        let dir = dmi_fixture(harness, addr, extra);
        let output = run_gen(&dir, &["--json"]);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{extra}: {value}");
        assert_eq!(value["error"]["code"], code, "{extra}: {value}");
    };
    // Not even one 32-bit register.
    refused(
        APB_SLAVE_HARNESS_TOML,
        1,
        "",
        "harness::terminator::apb_slave_address_width",
    );
    // A port that is no APB port.
    refused(
        APB_SLAVE_HARNESS_TOML,
        4,
        "o_dmi_irq: output logic,",
        "harness::terminator::apb_slave_stray_port",
    );
    // `reset` is for `dmi` only.
    refused(
        &format!("{APB_SLAVE_HARNESS_TOML}reset = \"i_rst\"\n"),
        4,
        "",
        "harness::terminator::key_not_applicable",
    );
}

fn axi_slave_fixture(harness_toml: &str, addr: u32, modport: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(dir.path().join("Harness.toml"), harness_toml).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    let body = if modport == "slave" {
        "    always_comb {\n        csr.awready = 0;\n        csr.wready = 0;\n        csr.bvalid = 0;\n        csr.bresp = $std::axi4_config::resp_variants::OKAY;\n        csr.bid = 0;\n        csr.buser = 0;\n        csr.arready = 0;\n        csr.rvalid = 0;\n        csr.rdata = 0;\n        csr.rresp = $std::axi4_config::resp_variants::OKAY;\n        csr.rid = 0;\n        csr.rlast = 0;\n        csr.ruser = 0;\n    }\n"
    } else {
        ""
    };
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        format!(
            "module dut_top (\n    i_clk: input clock,\n    i_rst: input reset,\n    csr  : modport $std::axi4_if::<$std::axi4_pkg::<{addr}, 4, 1, 1, 1, 1, 1, 1>>::{modport},\n) {{\n{body}}}\n"
        ),
    )
    .unwrap();
    dir
}

const AXI_SLAVE_HARNESS_TOML: &str = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\nbacking = \"slave\"\nports = [\"csr\"]\n";

/// A `slave` on a `::slave` AXI4 port: `hns::axi_host` drives it, held while
/// the DUT is reset, in a plain DUT region. A 32-bit address takes a moving
/// window.
#[test]
fn an_axi4_slave_is_driven_by_the_host_master() {
    let dir = axi_slave_fixture(AXI_SLAVE_HARNESS_TOML, 12, "slave");
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        squashed.contains("instu_haxi_csr:hns::axi_host::<"),
        "{top}"
    );
    assert!(squashed.contains("i_hold:dut_fence,"), "{top}");
    assert!(squashed.contains("csr:axi_csr,"), "{top}");
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    assert_eq!(map["regions"][0]["kind"], "dut", "{map:#}");
    assert_eq!(map["regions"][0]["size_bytes"], 4096, "{map:#}");

    let dir = axi_slave_fixture(
        &format!("{AXI_SLAVE_HARNESS_TOML}aperture = \"64k\"\n"),
        32,
        "slave",
    );
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    assert_eq!(map["regions"][0]["size_bytes"], 65536, "{map:#}");
}

/// What an AXI4 `slave` refuses, each with its own code.
#[test]
fn an_axi4_slave_that_does_not_fit_is_refused() {
    let refused = |harness: &str, addr: u32, modport: &str, code: &str| {
        let dir = axi_slave_fixture(harness, addr, modport);
        let output = run_gen(&dir, &["--json"]);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{modport}: {value}");
        assert_eq!(value["error"]["code"], code, "{modport}: {value}");
    };
    // The DUT reads a memory: that is `bram` or `dram`.
    refused(
        AXI_SLAVE_HARNESS_TOML,
        12,
        "master",
        "harness::terminator::axi_slave_not_a_slave",
    );
    // 4 GB does not fit the window without a moving one.
    refused(
        AXI_SLAVE_HARNESS_TOML,
        32,
        "slave",
        "harness::terminator::axi_slave_too_large",
    );
    // `dut_base` is for memories.
    refused(
        &format!("{AXI_SLAVE_HARNESS_TOML}dut_base = 0x1000\n"),
        12,
        "slave",
        "harness::terminator::key_not_applicable",
    );
}

/// On AXI4, `dut_base` puts `hns::axi_range` behind the fence: it takes the
/// base off and refuses what is outside, so a DUT address wider than the
/// controller's is fine. The base must keep bursts inside 4 KB.
#[test]
fn a_dut_base_on_an_axi4_port_goes_through_a_range_check() {
    let dir = dram_fixture();
    // A 32-bit DUT; Arty's controller has 28 bits.
    let src = dir.path().join("src").join("fixture.veryl");
    let dut = fs::read_to_string(&src)
        .unwrap()
        .replace("axi4_pkg::<28,", "axi4_pkg::<32,");
    fs::write(&src, dut).unwrap();
    let manifest = fs::read_to_string(dir.path().join("Harness.toml")).unwrap();
    let with = |base: &str| {
        fs::write(
            dir.path().join("Harness.toml"),
            format!("{manifest}dut_base = {base}\n"),
        )
        .unwrap();
        run_gen(&dir, &["--json"])
    };

    let output = with("0x8000_0000");
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        squashed.contains("instu_range_mem:hns::axi_range::<"),
        "{top}"
    );
    assert!(squashed.contains("BASE:64'h80000000,"), "{top}");
    // 64M words of 4 bytes.
    assert!(squashed.contains("SPAN:64'h10000000,"), "{top}");
    assert!(squashed.contains("m0:raxi_mem,"), "{top}");
    // The range check sets the width, so no widening.
    assert!(!squashed.contains("hns::axi_aw"), "{top}");
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    assert_eq!(map["dut_base"]["mem"], 0x8000_0000_u64, "{map:#}");
    assert!(
        map["registers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "mem_oor"),
        "{map:#}"
    );

    let output = with("0x8000_0800");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{value}");
    assert_eq!(
        value["error"]["code"], "harness::terminator::dut_base_not_4k",
        "{value}"
    );
}

/// The DUT cannot write a `bram_preload`. A write port is an error.
#[test]
fn a_preload_memory_the_dut_writes_is_rejected() {
    let dir = mem_fixture(&MEM_HARNESS_TOML.replace("\"bram\"", "\"bram_preload\""));
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"], "harness::terminator::preload_is_read_only",
        "{value}"
    );
    assert!(
        value["error"]["help"].as_str().unwrap().contains("bram"),
        "{value}"
    );
}

/// When the address space is too large, gen asks for a depth instead of using
/// a default.
#[test]
fn a_memory_with_a_huge_address_space_asks_for_a_depth() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(dir.path().join("Harness.toml"), MEM_HARNESS_TOML).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock    ,
    i_rst      : input  reset    ,
    o_ram_addr : output logic<32>,
    i_ram_rdata: input  logic<32>,
    o_ram_wdata: output logic<32>,
    o_ram_we   : output logic    ,
) {
    assign o_ram_addr  = 0;
    assign o_ram_wdata = 0;
    assign o_ram_we    = 0;
}
"#,
    )
    .unwrap();

    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"], "harness::terminator::address_space_too_large",
        "{value}"
    );
    // The help gives the fix (write `depth`) and says what happens out of range.
    let help = value["error"]["help"].as_str().unwrap();
    assert!(help.contains("depth ="), "{help}");
    assert!(help.contains("ram_oor"), "{help}");
}

/// A 64-bit address does not overflow. Real CPUs have this width.
///
/// Computing `1 << 64` would panic. With a depth given, gen passes, and since
/// some addresses cannot be reached, an out-of-range counter is added.
#[test]
fn a_memory_with_a_64_bit_address_does_not_overflow() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        format!("{MEM_HARNESS_TOML}depth = 4096\n"),
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock    ,
    i_rst      : input  reset    ,
    o_ram_addr : output logic<64>,
    i_ram_rdata: input  logic<32>,
    o_ram_wdata: output logic<32>,
    o_ram_we   : output logic    ,
) {
    assign o_ram_addr  = 0;
    assign o_ram_wdata = 0;
    assign o_ram_we    = 0;
}
"#,
    )
    .unwrap();

    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    // 4096 words do not cover a 64-bit address space, so out-of-range accesses are counted.
    assert!(
        map["registers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|register| register["name"] == "ram_oor"),
        "{map}"
    );
}

/// A memory that does not fit the board is rejected before synthesis.
#[test]
fn a_memory_that_does_not_fit_the_board_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        format!("{MEM_HARNESS_TOML}depth = 1048576\n"),
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock    ,
    i_rst      : input  reset    ,
    o_ram_addr : output logic<24>,
    i_ram_rdata: input  logic<32>,
    o_ram_wdata: output logic<32>,
    o_ram_we   : output logic    ,
) {
    assign o_ram_addr  = 0;
    assign o_ram_wdata = 0;
    assign o_ram_we    = 0;
}
"#,
    )
    .unwrap();
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"], "harness::feasibility::not_enough_bram",
        "{value}"
    );
}

/// The top connects the DUT in declaration order, and `[leave_open]` becomes `_`.
#[test]
fn the_top_connects_the_dut_and_leaves_open_ports_open() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\nports = [\"i_csr_wdata\"]\n\n[leave_open]\nports = [\"o_csr_rdata\"]\n",
    );
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    // The DUT is in another project, so its name is qualified.
    assert!(top.contains("inst u_dut: fixture::dut_top"), "{top}");
    // A [leave_open] output connects to `_`.
    assert!(top.contains("o_csr_rdata: _"), "{top}");
    // The DUT clock and reset come from the generated clock module.
    assert!(top.contains("i_clk : clk_c0"), "{top}");
    assert!(top.contains("i_rst : rst_c0"), "{top}");

    // All of the output passes the analyzer.
    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// The transport closes the register window: a JTAG bridge and an AXI4-Lite slave.
#[test]
fn the_transport_closes_the_register_window() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    // The top exposes only the board clock and reset. The CSR bus stays inside.
    // The bridge is our own, not a Vivado IP.
    assert!(top.contains("inst u_jtag: hns::bscan"), "{top}");
    assert!(top.contains("inst u_axil: hns::axil"), "{top}");
    assert!(
        !top.contains("i_csr_addr"),
        "the CSR bus must not leak to the top:\n{top}"
    );

    // The JTAG CDC is inside `hns::dr`. The top has no crossing, so it needs
    // no `unsafe (cdc)` (the compiler does not warn about extra ones).
    assert_eq!(top.matches("unsafe (cdc)").count(), 0, "{top}");

    // No Vivado JTAG IP is generated.
    assert!(
        !dir.path().join("hns/syn/jtag_axi.tcl").exists(),
        "the Vivado JTAG IP is gone"
    );

    // TCK and the harness clock are asynchronous. This is stated with
    // `set_clock_groups -asynchronous`, not hidden with a false path.
    let xdc = fs::read_to_string(dir.path().join("hns/syn/harness.xdc")).unwrap();
    assert!(!has_command(&xdc, "set_false_path"), "{xdc}");

    // Vivado does not create the TCK clock by itself. Without it, the bridge
    // CDC is never analyzed.
    assert!(has_command(&xdc, "create_clock -name hns_tck"), "{xdc}");

    // Only one group is written. Listing the other clocks misses the MMCM
    // clocks, which do not exist yet when this XDC is read, and the paths to
    // them fail timing. A single group means "asynchronous to all others".
    assert!(
        has_command(&xdc, "set_clock_groups -asynchronous -group $hns_tck"),
        "{xdc}"
    );
    assert!(!has_command(&xdc, "set hns_others"), "{xdc}");

    // The AXI4-Lite slave is a part in the `hns` package, not a generated file.
    assert!(
        !dir.path().join("hns/src/hns_axil.veryl").exists(),
        "axil is a package part now, not a generated file"
    );

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// The whole build flow is generated.
#[test]
fn the_build_flow_is_generated() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &[]);
    assert_eq!(output.status.code(), Some(0));

    for name in [
        "board.xdc",
        "board.tcl",
        "harness.xdc",
        "ip.tcl",
        "synth.tcl",
        "mmcm.tcl",
        "Makefile",
    ] {
        assert!(
            dir.path().join("hns/syn").join(name).is_file(),
            "hns/syn/{name} is missing"
        );
    }

    let board = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    // Pins come from the target description (Arty: clock on E3, reset on C2).
    assert!(board.contains("PACKAGE_PIN E3"), "{board}");
    assert!(board.contains("PACKAGE_PIN C2"), "{board}");
    // The MMCM IP defines the input clock period. Defining it here overrides
    // the IP (CRITICAL WARNING 18-1055).
    assert!(!board.contains("create_clock"), "{board}");
    let mmcm = fs::read_to_string(dir.path().join("hns/syn/mmcm.tcl")).unwrap();
    assert!(mmcm.contains("CONFIG.PRIM_IN_FREQ {100.000}"), "{mmcm}");

    // No false path. Synchronizers get only ASYNC_REG.
    let harness = fs::read_to_string(dir.path().join("hns/syn/harness.xdc")).unwrap();
    assert!(harness.contains("ASYNC_REG"), "{harness}");
    assert!(!has_command(&harness, "set_false_path"), "{harness}");

    let synth = fs::read_to_string(dir.path().join("hns/syn/synth.tcl")).unwrap();
    // The synthesis top is the emitted name (Veryl adds the project name as a prefix).
    assert!(synth.contains("set top      {fixture_hns_top}"), "{synth}");
    // RTL is read from the harness project's filelist, not listed by hand.
    assert!(synth.contains("fixture_hns.f"), "{synth}");

    let makefile = fs::read_to_string(dir.path().join("hns/syn/Makefile")).unwrap();
    // Some environments export `VIVADO` as the install directory.
    assert!(makefile.contains("VIVADO_BIN"), "{makefile}");
    assert!(!makefile.contains("VIVADO ?="), "{makefile}");

    let ip = fs::read_to_string(dir.path().join("hns/syn/ip.tcl")).unwrap();
    // No out-of-context synthesis, so synth_ip is not called. A comment in
    // the file mentions it, so check only the lines that run.
    assert!(
        !ip.lines()
            .any(|line| line.trim_start().starts_with("synth_ip")),
        "{ip}"
    );
    assert!(ip.contains("file mkdir $ip_dir"), "{ip}");

    // Without `[vivado] tcl`, every step runs with the default directive.
    assert!(synth.contains("set ROUTE_DIRECTIVE"), "{synth}");
    assert!(
        synth.contains("route_design    -directive $ROUTE_DIRECTIVE"),
        "{synth}"
    );
    assert!(!has_command(&synth, "source user.tcl"), "{synth}");
    assert!(!dir.path().join("hns/syn/user.tcl").exists());
}

/// `[vivado] tcl` is copied beside `synth.tcl` and sourced before
/// `synth_design`, after the defaults, so it can change them. Removing the key
/// removes the copy.
#[test]
fn vivado_tcl_is_sourced_before_synthesis() {
    let toml = format!("{HARNESS_TOML}\n[vivado]\ntcl = \"vivado.tcl\"\n");
    let dir = fixture(&veryl_toml(), &toml);
    fs::write(
        dir.path().join("vivado.tcl"),
        "set PLACE_DIRECTIVE SSI_SpreadLogic_high\n",
    )
    .unwrap();
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let user = fs::read_to_string(dir.path().join("hns/syn/user.tcl")).unwrap();
    assert!(user.contains("veryl-harness:generated"), "{user}");
    assert!(
        user.contains("set PLACE_DIRECTIVE SSI_SpreadLogic_high"),
        "{user}"
    );

    let synth = fs::read_to_string(dir.path().join("hns/syn/synth.tcl")).unwrap();
    let default = synth.find("set PLACE_DIRECTIVE").unwrap();
    let source = synth.find("source user.tcl").unwrap();
    let synth_design = synth.find("synth_design -top").unwrap();
    assert!(default < source && source < synth_design, "{synth}");

    fs::write(dir.path().join("Harness.toml"), HARNESS_TOML).unwrap();
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));
    assert!(!dir.path().join("hns/syn/user.tcl").exists());
}

/// A wrong path in `[vivado] tcl` is an error, not a silent default build.
#[test]
fn a_missing_vivado_tcl_is_refused() {
    let toml = format!("{HARNESS_TOML}\n[vivado]\ntcl = \"nowhere.tcl\"\n");
    let dir = fixture(&veryl_toml(), &toml);
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"],
        "harness::manifest::vivado_tcl_unreadable"
    );
}

/// `[vivado] xdc` files are copied beside `synth.tcl` in order and read after
/// the harness's constraints, before `user.tcl`, so the Tcl can still change
/// them. One path or a list. Removing the key removes the copies.
#[test]
fn vivado_xdc_is_read_after_the_harness_constraints() {
    let toml = format!(
        "{HARNESS_TOML}\n[vivado]\ntcl = \"vivado.tcl\"\nxdc = [\"a/dut.xdc\", \"b/dut.xdc\"]\n"
    );
    let dir = fixture(&veryl_toml(), &toml);
    fs::write(dir.path().join("vivado.tcl"), "set OPT_DIRECTIVE Explore\n").unwrap();
    for (sub, text) in [("a", "# first\n"), ("b", "# second\n")] {
        fs::create_dir_all(dir.path().join(sub)).unwrap();
        fs::write(dir.path().join(sub).join("dut.xdc"), text).unwrap();
    }
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let syn = dir.path().join("hns/syn");
    let first = fs::read_to_string(syn.join("user1.xdc")).unwrap();
    let second = fs::read_to_string(syn.join("user2.xdc")).unwrap();
    assert!(first.contains("veryl-harness:generated") && first.contains("# first"));
    assert!(second.contains("# second"), "{second}");

    let synth = fs::read_to_string(syn.join("synth.tcl")).unwrap();
    let harness = synth.find("read_xdc -unmanaged harness.xdc").unwrap();
    let one = synth.find("read_xdc -unmanaged user1.xdc").unwrap();
    let two = synth.find("read_xdc -unmanaged user2.xdc").unwrap();
    let tcl = synth.find("source user.tcl").unwrap();
    assert!(harness < one && one < two && two < tcl, "{synth}");

    // One path, not a list.
    let toml = format!("{HARNESS_TOML}\n[vivado]\nxdc = \"a/dut.xdc\"\n");
    fs::write(dir.path().join("Harness.toml"), toml).unwrap();
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));
    assert!(syn.join("user1.xdc").exists());
    assert!(!syn.join("user2.xdc").exists());

    fs::write(dir.path().join("Harness.toml"), HARNESS_TOML).unwrap();
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));
    assert!(!syn.join("user1.xdc").exists());
    let synth = fs::read_to_string(syn.join("synth.tcl")).unwrap();
    assert!(!synth.contains("user1.xdc"), "{synth}");
}

/// A wrong path in `[vivado] xdc` is an error: a missing constraint would
/// only show up as a timing or CDC fault on the board.
#[test]
fn a_missing_vivado_xdc_is_refused() {
    let toml = format!("{HARNESS_TOML}\n[vivado]\nxdc = [\"nowhere.xdc\"]\n");
    let dir = fixture(&veryl_toml(), &toml);
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        value["error"]["code"],
        "harness::manifest::vivado_xdc_unreadable"
    );
}

#[allow(dead_code)]
fn which_tclsh() -> Result<std::path::PathBuf, ()> {
    for dir in std::env::var("PATH").unwrap_or_default().split(':') {
        for name in ["tclsh", "tclsh8.6"] {
            let path = std::path::Path::new(dir).join(name);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err(())
}

/// One write is exactly one beat.
///
/// When the host drives `valid` of a `valid_ready` bundle, the CSR clears it
/// itself when it sees `ready`. JTAG works in ms and the DUT in ns, so without
/// this a single write of 1 sends hundreds of thousands of beats.
#[test]
fn a_host_driven_valid_clears_itself() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.csr]\ncontract = \"valid_ready\"\nbacking = \"reg\"\nports = { valid = \"i_csr_wdata\", ready = \"o_csr_rdata\" }\n",
    );
    let output = run_gen(&dir, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csr = tight(&fs::read_to_string(dir.path().join("hns/src/csr.veryl")).unwrap());
    // The CSR clears valid itself once the transfer happens.
    assert!(csr.contains("reg_i_csr_wdata = 0;"), "{csr}");
    // The clear comes before the write. In the other order, a new beat from
    // the host would be lost.
    let clear_at = csr.find("reg_i_csr_wdata != 0").expect("no self-clear");
    let write_at = csr.find("if i_we").expect("no write decode");
    assert!(
        clear_at < write_at,
        "the clear must come before the write:\n{csr}"
    );

    // The map says so too, so the host can read back whether the beat was taken.
    let regs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
            .unwrap();
    let valid = regs["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "i_csr_wdata")
        .unwrap();
    assert_eq!(valid["self_clearing"]["on"], "o_csr_rdata");
    assert_eq!(valid["self_clearing"]["role"], "ready");

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// A differential clock and an active-high board reset (VCU118).
///
/// The board reset polarity and the DUT reset polarity are independent, and
/// the harness converts between them. On Arty both are active low, so Arty
/// alone cannot show this.
#[test]
fn a_differential_clock_and_an_active_high_board_reset() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        // VCU118 provides jtag and pcie, so one must be chosen. This test is
        // about the clock and reset, so jtag is enough.
        .args(["gen", "--target", "xilinx/vcu118", "--transport", "jtag"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let clk = tight(&fs::read_to_string(dir.path().join("hns/src/clk.veryl")).unwrap());
    // A differential clock comes in on two ports and goes to the IP's p/n.
    assert!(clk.contains("i_sys_clk_p: input 'sys clock"), "{clk}");
    assert!(clk.contains("clk_in1_p: i_sys_clk_p"), "{clk}");
    assert!(clk.contains("clk_in1_n: i_sys_clk_n"), "{clk}");
    // The board reset is active high. The DUT gets the project polarity (async_low).
    assert!(
        clk.contains("i_sys_rst : input 'sys reset_async_high"),
        "{clk}"
    );
    assert!(
        clk.contains("o_rst_c0 : output 'c0 reset_async_low"),
        "{clk}"
    );
    // `reset` is a Veryl keyword, so it is written as a raw identifier.
    assert!(clk.contains("r#reset : i_sys_rst"), "{clk}");

    let xdc = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    assert!(xdc.contains("PACKAGE_PIN AY24"), "{xdc}");
    assert!(xdc.contains("PACKAGE_PIN AY23"), "{xdc}");
    assert!(xdc.contains("PACKAGE_PIN L19"), "{xdc}");
    // The MMCM IP defines the input clock period, for a differential clock too.
    assert_eq!(xdc.matches("create_clock").count(), 0, "{xdc}");

    let mmcm = fs::read_to_string(dir.path().join("hns/syn/mmcm.tcl")).unwrap();
    assert!(mmcm.contains("CONFIG.PRIM_IN_FREQ {125.000}"), "{mmcm}");
    assert!(mmcm.contains("Differential_clock_capable_pin"), "{mmcm}");
    assert!(mmcm.contains("CONFIG.RESET_TYPE {ACTIVE_HIGH}"), "{mmcm}");

    let mut metadata = veryl_metadata::Metadata::load(dir.path().join("Veryl.toml")).unwrap();
    harness::dut::analyze(&mut metadata).expect("the generated harness must compile");
}

/// A DUT port that is an unpacked array (`logic<8> [4]`) fails before anything
/// is written. Otherwise Vivado reports `type mismatch in port association`
/// only after it has elaborated the whole DUT.
#[test]
fn gen_rejects_an_unpacked_array_port_without_writing_anything() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock       ,
    i_rst      : input  reset       ,
    i_csr_wdata: input  logic<8>    ,
    o_csr_rdata: output logic<8> [4],
) {
    always_ff {
        if_reset {
            for i in 0..4 {
                o_csr_rdata[i] = 0;
            }
        } else {
            for i in 0..4 {
                o_csr_rdata[i] = i_csr_wdata;
            }
        }
    }
}
"#,
    )
    .unwrap();

    let out = run_gen(&dir, &[]);
    assert_ne!(
        out.status.code(),
        Some(0),
        "an array port must not generate"
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("o_csr_rdata"), "{stderr}");
    assert!(stderr.contains("unpacked array"), "{stderr}");
    // The help gives the fix: the flattened width, or leaving the port open.
    assert!(stderr.contains("logic<32>"), "{stderr}");
    assert!(stderr.contains("leave_open"), "{stderr}");

    assert!(
        !dir.path().join("hns").exists(),
        "gen must not start writing what check rejects"
    );
}

/// `harness.xdc` is Tcl: it checks that the synchronizer cells exist before it
/// constrains them. A plain `read_xdc` does not accept control flow; it reports
/// `CRITICAL WARNING: [Designutils 20-1307]` and skips the file, so
/// `ASYNC_REG` is never applied. The content and the way it is read go
/// together, so they are tested together.
#[test]
fn a_tcl_harness_xdc_is_read_unmanaged() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));

    let syn = dir.path().join("hns").join("syn");
    let xdc = fs::read_to_string(syn.join("harness.xdc")).unwrap();
    let synth = fs::read_to_string(syn.join("synth.tcl")).unwrap();

    let is_tcl = xdc.contains("if {") || xdc.contains("foreach ");
    assert!(
        is_tcl,
        "harness.xdc is no longer Tcl; review this test:\n{xdc}"
    );
    assert!(
        synth.contains("read_xdc -unmanaged harness.xdc"),
        "an XDC with Tcl must be read with -unmanaged:\n{synth}"
    );
    assert!(
        !synth.contains("read_xdc harness.xdc"),
        "a plain read_xdc is still there:\n{synth}"
    );
    // board.xdc is plain XDC and does not need -unmanaged.
    assert!(synth.contains("read_xdc board.xdc"), "{synth}");
}

/// A port terminated with `[pin]` becomes a top port and gets an XDC
/// constraint. The pin number comes from the target description, so the
/// manifest holds only the resource name.
#[test]
fn a_pin_bound_port_reaches_the_top_and_the_xdc() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [pin]\no_uart_tx = \"uart_tx\"\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
    o_uart_tx  : output logic   ,
) {
    always_ff {
        if_reset {
            o_csr_rdata = 0;
            o_uart_tx   = 0;
        } else {
            o_csr_rdata = i_csr_wdata;
            o_uart_tx   = i_csr_wdata[0];
        }
    }
}
"#,
    )
    .unwrap();

    let out = run_gen(&dir, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the [pin] harness does not check:\n{why}");
    }

    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    assert!(
        tight(&top).contains("o_uart_tx: output 'c0 logic"),
        "the pin port should reach hns_top with its clock domain:\n{top}"
    );

    let xdc = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    // Arty's uart_tx is D10 / LVCMOS33 (from the board file).
    assert!(xdc.contains("PACKAGE_PIN D10"), "{xdc}");
    assert!(xdc.contains("IOSTANDARD LVCMOS33"), "{xdc}");
    assert!(xdc.contains("get_ports { o_uart_tx }"), "{xdc}");

    // The port is in no bundle but is terminated: a pin is a kind of terminator.
    let regs = fs::read_to_string(dir.path().join("hns/regs.json")).unwrap();
    assert!(
        !regs.contains("o_uart_tx"),
        "a pin port is not a register:\n{regs}"
    );
}

/// Tri-state and bidirectional pins: the DUT gives plain ports (`o`, `t`
/// with 1 = high impedance, `i`), and the top makes `o_<resource>` /
/// `io_<resource>` with one constraint per bit. An input with
/// `sync = false` reaches the DUT as it is.
#[test]
fn tristate_pins_reach_the_top_and_the_xdc() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [pin]\n\
         o_dout = { pin = \"cfg_dat\", t = \"o_dout_t\", i = \"i_din\", sync = false }\n\
         o_cs   = { pin = \"cfg_cs\", t = \"o_cs_t\" }\n\
         i_rx   = { pin = \"uart_rx\", sync = false }\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );
    fs::write(
        dir.path().join("pads.toml"),
        "[pins.cfg_dat]\npin = [\"K1\", \"K2\", \"K3\", \"K4\"]\nstandard = \"LVCMOS33\"\ndirection = \"inout\"\n\n\
         [pins.cfg_cs]\npin = \"L1\"\nstandard = \"LVCMOS33\"\ndirection = \"output\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
    o_dout     : output logic<4>,
    o_dout_t   : output logic<4>,
    i_din      : input  logic<4>,
    o_cs       : output logic   ,
    o_cs_t     : output logic   ,
    i_rx       : input  logic   ,
) {
    always_ff {
        if_reset {
            o_csr_rdata = 0;
        } else {
            o_csr_rdata = {i_din, 3'b0, i_rx};
        }
    }
    assign o_dout   = i_csr_wdata[3:0];
    assign o_dout_t = i_csr_wdata[7:4];
    assign o_cs     = i_csr_wdata[0];
    assign o_cs_t   = i_csr_wdata[1];
}
"#,
    )
    .unwrap();

    let out = run_gen(&dir, &["--target-patch", "pads.toml"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the tri-state harness does not check:\n{why}");
    }

    let squash = |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let top = squash(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    for want in [
        "io_cfg_dat:inout'c0trilogic<4>,",
        "o_cfg_cs:output'c0trilogic,",
        "i_rx:input'c0logic,",
        "assignio_cfg_dat[b]=ifpin_o_dout_t[b]?1'bz:pin_o_dout[b];",
        "assignpin_i_din=io_cfg_dat;",
        "assigno_cfg_cs=ifpin_o_cs_t?1'bz:pin_o_cs;",
        "o_dout:pin_o_dout,",
        "i_din:pin_i_din,",
        "i_rx:i_rx,",
    ] {
        assert!(top.contains(want), "missing `{want}`:\n{top}");
    }

    let xdc = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    for want in [
        "PACKAGE_PIN K1 IOSTANDARD LVCMOS33 } [get_ports { io_cfg_dat[0] }]",
        "PACKAGE_PIN K4 IOSTANDARD LVCMOS33 } [get_ports { io_cfg_dat[3] }]",
        "PACKAGE_PIN L1 IOSTANDARD LVCMOS33 } [get_ports { o_cfg_cs }]",
        "[get_ports { i_rx }]",
    ] {
        assert!(xdc.contains(want), "missing `{want}`:\n{xdc}");
    }
    // Only where the pins are. Their timing is the DUT's to state.
    assert!(!xdc.contains("set_input_delay"), "{xdc}");
    assert!(!xdc.contains("set_output_delay"), "{xdc}");
}

/// An unknown resource name fails and lists the resources the target has.
#[test]
fn gen_rejects_an_unknown_pin_resource() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [pin]\no_uart_tx = \"led0\"\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
    o_uart_tx  : output logic   ,
) {
    assign o_csr_rdata = i_csr_wdata;
    assign o_uart_tx   = i_csr_wdata[0];
    let _unused: logic = i_clk | i_rst;
}
"#,
    )
    .unwrap();

    let out = run_gen(&dir, &[]);
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("led0"), "{stderr}");
    assert!(stderr.contains("uart_tx"), "{stderr}");
    assert!(
        !dir.path().join("hns").exists(),
        "nothing should be written"
    );
}

/// On a board whose USB-UART the FPGA cannot drive, `[heartbeat]` is refused
/// with the fix: remove it, not name the same pin again.
#[test]
fn a_heartbeat_on_a_board_without_output_pins_says_to_remove_it() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n\
         [heartbeat]\npin = \"uart_tx\"\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "digilent/pynq-z1"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no_output_pin"), "{stderr}");
    assert!(stderr.contains("Remove [heartbeat]"), "{stderr}");
    assert!(
        !dir.path().join("hns").exists(),
        "nothing should be written"
    );
}

/// `[heartbeat]` adds a UART, outside the transport, that sends one line per
/// second. The magic and the map hash are fixed at generation, so the whole
/// line is a constant.
#[test]
fn a_heartbeat_emits_a_uart_that_repeats_the_identity_line() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n\
         [heartbeat]\npin = \"uart_tx\"\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );

    let out = run_gen(&dir, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let uart = fs::read_to_string(dir.path().join("hns/src/uart.veryl")).unwrap();
    // 100 MHz / 115200 = 868.
    assert!(tight(&uart).contains("const DIV: u32 = 868;"), "{uart}");
    // The line starts with "hns ", then the magic in hex.
    assert!(uart.contains("8'h68"), "'h' should be in the line:\n{uart}");
    assert!(
        uart.contains("8'h0a"),
        "the line should end with LF:\n{uart}"
    );

    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    assert!(tight(&top).contains("o_uart_tx: output 'c0 logic"), "{top}");
    assert!(top.contains("inst u_uart: uart"), "{top}");

    let xdc = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    assert!(xdc.contains("PACKAGE_PIN D10"), "{xdc}");
    assert!(xdc.contains("get_ports { o_uart_tx }"), "{xdc}");
}

/// A baud rate too fast for the clock is rejected at generation.
#[test]
fn a_baud_the_clock_cannot_divide_is_rejected() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 1\n\n\
         [heartbeat]\npin = \"uart_tx\"\nbaud = 3000000\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n",
    );

    let out = run_gen(&dir, &[]);
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("clocks per bit"), "{stderr}");
    assert!(
        !dir.path().join("hns").exists(),
        "nothing should be written"
    );
}

/// The DUT project does not need to declare `hns`.
///
/// The output is a separate project, and gen writes its `Veryl.toml`. The
/// DUT does not use `hns` parts. If the DUT declares `hns`, that declaration
/// is used, so a local checkout or a pinned rev is kept.
#[test]
fn a_project_that_does_not_declare_hns_gets_the_default() {
    let plain = "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n\
                 [build]\nreset_type = \"async_low\"\n";
    let dir = fixture(plain, HARNESS_TOML);

    let out = run_gen(&dir, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let toml = fs::read_to_string(dir.path().join("hns/Veryl.toml")).unwrap();
    assert!(toml.contains("hns = { git ="), "{toml}");

    // Veryl must accept it. A git dependency without `version` stops
    // `veryl build` with `InvalidDependency: version is not specified`, although
    // gen passes. Check with Veryl's own types, not by spelling.
    let value: toml::Table = toml.parse().unwrap();
    let hns = value
        .get("dependencies")
        .and_then(|d| d.get("hns"))
        .expect("the generated project depends on hns");
    assert!(hns.get("git").is_some(), "{hns}");
    assert!(hns.get("version").is_some(), "{hns}");
    // The version is the one `hns` declares, so it is kept in one place.
    let package: toml::Table = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rtl/hns/Veryl.toml"),
    )
    .unwrap()
    .parse()
    .unwrap();
    assert_eq!(
        hns.get("version").and_then(|v| v.as_str()),
        package["project"]["version"].as_str(),
        "{hns}"
    );
    // Veryl can load it as is.
    veryl_metadata::Metadata::load(dir.path().join("hns/Veryl.toml")).unwrap();

    // If the DUT declares `hns`, that declaration is used.
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));
    let toml = fs::read_to_string(dir.path().join("hns/Veryl.toml")).unwrap();
    assert!(toml.contains("hns = { path ="), "{toml}");
}

/// The TCK limit comes from the target description. If it is missing, gen
/// fails instead of using a default: if the host ran TCK faster, the timing
/// analysis would not describe the real design.
#[test]
fn gen_needs_the_target_to_say_how_fast_tck_may_run() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);

    // A patch removes `[jtag] max_tck_mhz` from the target.
    let patch = dir.path().join("no-tck.toml");
    fs::write(&patch, "[jtag]\nmax_tck_mhz = \"\"\n").unwrap();

    let out = run_gen(&dir, &["--target-patch", patch.to_str().unwrap()]);
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("max_tck_mhz"), "{stderr}");
    assert!(stderr.contains("constrains the bridge"), "{stderr}");
}

/// The BAR aperture width reaches the generated top.
///
/// The completer passes the request address as is, with the BAR base (set by
/// the BIOS) still in it. Only narrowing the master's address width to the BAR
/// size makes it BAR-relative. With the default 32 bits, every access fails the
/// window range check: it returns SLVERR, yet the host sees a plausible value
/// (seen on a real VCU118). The width comes from `bar_bytes`, so both the
/// default and changed values are tested.
#[test]
fn the_bar_aperture_reaches_the_generated_top() {
    for (bar_bytes, bits) in [(None, 12), (Some(8192), 13), (Some(1 << 20), 20)] {
        let mut harness_toml = HARNESS_TOML.to_string();
        if let Some(bytes) = bar_bytes {
            harness_toml.push_str(&format!("\n[pcie]\nbar_bytes = {bytes}\n"));
        }
        let dir = fixture(&veryl_toml(), &harness_toml);
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(["gen", "--target", "xilinx/vcu118", "--transport", "pcie"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
        assert!(
            top.contains(&format!("BAR_ADDR_WIDTH: {bits},")),
            "bar_bytes {bar_bytes:?} should give {bits} address bits\n{top}"
        );
    }
}

/// `host_transport` in Harness.toml picks the transport, `--transport`
/// overrides it, and `harness.json` keeps only the command line, so `update`
/// reads the key again.
#[test]
fn host_transport_in_the_manifest_is_overridden_by_the_command_line() {
    let harness_toml = format!("host_transport = \"pcie\"\n\n{HARNESS_TOML}");
    let dir = fixture(&veryl_toml(), &harness_toml);
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run(&["gen", "--target", "xilinx/vcu118", "-o", "pcie"]);
    assert!(dir.path().join("pcie/syn/pcie.tcl").is_file());
    let record = fs::read_to_string(dir.path().join("pcie/harness.json")).unwrap();
    assert!(record.contains("\"transport\": null"), "{record}");
    run(&["update", "-o", "pcie"]);
    assert!(dir.path().join("pcie/syn/pcie.tcl").is_file());

    run(&[
        "gen",
        "--target",
        "xilinx/vcu118",
        "--transport",
        "jtag",
        "-o",
        "jtag",
    ]);
    assert!(!dir.path().join("jtag/syn/pcie.tcl").exists());
}

/// The class code reaches the PCIe IP in the form each IP takes. On the PCIE3
/// IP `PF0_CLASS_CODE` cannot be set: Vivado ignored it with a warning, and
/// the KCU105 reported `058000`. That IP builds it from three parts.
#[test]
fn the_class_code_reaches_both_pcie_ips() {
    for (class_code, want) in [(None, "ff0000"), (Some("0x120000"), "120000")] {
        let mut harness_toml = HARNESS_TOML.to_string();
        if let Some(code) = class_code {
            harness_toml.push_str(&format!("\n[pcie]\nclass_code = {code}\n"));
        }
        let dir = fixture(&veryl_toml(), &harness_toml);
        for target in ["xilinx/vcu118", "xilinx/kcu105"] {
            let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
                .args(["gen", "--target", target, "--transport", "pcie"])
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(0),
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let tcl = fs::read_to_string(dir.path().join("hns/syn/pcie.tcl")).unwrap();
            if target == "xilinx/vcu118" {
                assert!(
                    tcl.contains(&format!("CONFIG.PF0_CLASS_CODE {{{want}}}")),
                    "{tcl}"
                );
            } else {
                assert!(!tcl.contains("PF0_CLASS_CODE"), "{tcl}");
                let parts = [
                    ("base", &want[0..2]),
                    ("sub", &want[2..4]),
                    ("interface", &want[4..6]),
                ];
                for (part, value) in parts {
                    assert!(
                        tcl.contains(&format!("CONFIG.pf0_class_code_{part} {{{value}}}")),
                        "{part}\n{tcl}"
                    );
                }
            }
            let regs: serde_json::Value = serde_json::from_str(
                &fs::read_to_string(dir.path().join("hns/regs.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                regs["pcie"]["class_code"].as_u64(),
                Some(u64::from_str_radix(want, 16).unwrap())
            );
        }
    }
}

/// A board with `[flash]` gets the boot settings in its XDC, the flash part in
/// board.tcl, and `make mcs` / `make flash`. A board without one gets none of
/// it, so its bitstream is the same as before.
#[test]
fn a_board_with_a_flash_gets_the_flash_targets() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    for (target, flash) in [("alibaba/as02mc04", true), ("digilent/arty-a7-35", false)] {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(["gen", "--target", target, "--transport", "jtag"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let syn = dir.path().join("hns/syn");
        let xdc = fs::read_to_string(syn.join("board.xdc")).unwrap();
        let tcl = fs::read_to_string(syn.join("board.tcl")).unwrap();
        let make = fs::read_to_string(syn.join("Makefile")).unwrap();
        assert_eq!(xdc.contains("CONFIG_MODE SPIx4"), flash, "{target}\n{xdc}");
        assert_eq!(
            xdc.contains("BITSTREAM.GENERAL.COMPRESS true"),
            flash,
            "{target}"
        );
        assert_eq!(
            tcl.contains("set ::hns::flash_part      {mt25qu256-spi-x1_x2_x4}"),
            flash,
            "{target}\n{tcl}"
        );
        assert_eq!(make.contains("\nflash:\n"), flash, "{target}\n{make}");
        assert_eq!(syn.join("mcs.tcl").exists(), flash, "{target}");
        assert_eq!(syn.join("flash.tcl").exists(), flash, "{target}");
    }
}

/// `block` and `gt_quad` in the target place the hard block and lane 0, on
/// every board: the IP's own defaults match some card edges and not others.
/// A KU3P (`kintexuplus`) gets the same IP as a VU9P.
#[test]
fn the_gt_quad_reaches_the_pcie_ip() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    for (target, ip, quad, site) in [
        (
            "alibaba/as02mc04",
            "pcie4_uscale_plus",
            "GTY_Quad_225",
            "X0Y0",
        ),
        ("xilinx/vcu118", "pcie4_uscale_plus", "GTY_Quad_227", "X1Y2"),
        ("xilinx/kcu105", "pcie3_ultrascale", "GTH_Quad_225", "X0Y0"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(["gen", "--target", target, "--transport", "pcie"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let tcl = fs::read_to_string(dir.path().join("hns/syn/pcie.tcl")).unwrap();
        assert!(tcl.contains(&format!("create_ip -name {ip}")), "{tcl}");
        assert!(tcl.contains("CONFIG.mode_selection {Advanced}"), "{tcl}");
        assert!(tcl.contains("CONFIG.en_gt_selection {true}"), "{tcl}");
        assert!(
            tcl.contains(&format!("CONFIG.select_quad {{{quad}}}")),
            "{tcl}"
        );
        assert!(
            tcl.contains(&format!("CONFIG.pcie_blk_locn {{{site}}}")),
            "{tcl}"
        );
    }
}

/// On a board whose board reset is PERST# (one pin), the top has one port for
/// both: the harness takes its reset from PERST#, and only the PCIe XDC holds
/// the pin. A description that gives the pin two polarities is refused.
#[test]
fn a_board_reset_that_is_perst_shares_one_port() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let shared = dir.path().join("shared.toml");
    fs::write(
        &shared,
        "[resets.sys]\npin = \"AM17\"\nstandard = \"LVCMOS18\"\nactive = \"low\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "xilinx/vcu118", "--transport", "pcie"])
        .arg("--target-patch")
        .arg(&shared)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    assert!(!top.contains("i_sys_rst: input"), "{top}");
    assert!(top.contains("assign sys_rst = i_pcie_reset_n;"), "{top}");
    let board = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    assert!(!board.contains("i_sys_rst"), "{board}");
    let pcie = fs::read_to_string(dir.path().join("hns/syn/pcie.xdc")).unwrap();
    assert!(pcie.contains("PACKAGE_PIN AM17"), "{pcie}");

    // The same pin, but active high: refused.
    let high = dir.path().join("high.toml");
    fs::write(
        &high,
        "[resets.sys]\npin = \"AM17\"\nstandard = \"LVCMOS18\"\nactive = \"high\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args([
            "check",
            "--json",
            "--target",
            "xilinx/vcu118",
            "--transport",
            "pcie",
        ])
        .arg("--target-patch")
        .arg(&high)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{value:#}");
    assert_eq!(
        value["error"]["code"], "harness::plan::shared_reset_mismatch",
        "{value:#}"
    );
}

/// A [pcie] without `gt_quad` is refused, and the error names the key.
#[test]
fn a_pcie_target_without_the_gt_quad_is_refused() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let target = dir.path().join("board.toml");
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/targets/targets/xilinx/vcu118/default.toml");
    let text = fs::read_to_string(shipped).unwrap();
    let without: String = text
        .lines()
        .filter(|line| !line.starts_with("gt_quad"))
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(&target, without).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["check", "--json", "--transport", "pcie", "--target-file"])
        .arg(&target)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{value:#}");
    assert_eq!(
        value["error"]["code"], "harness::plan::target_has_no_pcie_pins",
        "{value:#}"
    );
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("`gt_quad`"),
        "{value:#}"
    );
}

/// `--transport` without a target is refused.
///
/// A transport has meaning only against the target's `provides.transport`.
/// Ignoring it silently would make an option that has no effect.
#[test]
fn a_transport_without_a_target_is_refused() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    for transport in ["pcie", "jtag", "nonsense"] {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(["check", "--transport", transport])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_ne!(output.status.code(), Some(0), "{transport} was accepted");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("transport_needs_a_target"), "{stderr}");
        // The message says how to fix it.
        assert!(stderr.contains("--target"), "{stderr}");
    }

    // With a target, it passes.
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args([
            "check",
            "--target",
            "digilent/arty-a7-35",
            "--transport",
            "jtag",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// An AXI4 modport port passes with neither `ports` nor `contract`.
///
/// AXI4 has about 40 signals. The type gives direction and widths, and AXI4
/// defines its own flow control, so the manifest needs only `backing`.
///
/// `bram` says where the data lives, which is separate from the port shape.
/// `dram` would be refused here: this 32-bit port does not match the 128-bit
/// controller.
#[test]
fn an_axi4_bundle_needs_only_its_backing() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Veryl.toml"),
        "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    mem  : modport $std::axi4_if::<$std::axi4_pkg::<32, 4, 4, 1, 1, 1, 1, 1>>::master,
) {
    always_comb {
        mem.awvalid = 0;
    }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n[bundle.mem]\nbacking = \"bram\"\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["check", "--target", "digilent/arty-a7-35", "--verbose"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Shown decoded. The IR spelling `__axi4_pkg__32__4__4__1__1__1__1__1`
    // does not show widths or direction.
    assert!(
        stdout.contains("axi4 master addr=32 data=32 id=4"),
        "{stdout}"
    );
    // The role is `axi4`, not payload.
    assert!(stdout.contains("axi4"), "{stdout}");
    assert!(stdout.contains("backing=bram"), "{stdout}");
}

/// A DUT with one AXI4 master, backed by `dram`.
fn dram_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Veryl.toml"),
        "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n[build]\nreset_type = \"async_low\"\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    mem  : modport $std::axi4_if::<$std::axi4_pkg::<28, 4, 8, 1, 1, 1, 1, 1>>::master,
) {
    always_comb {
        mem.awvalid = 0;
    }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"dram\"\ndepth = \"64M\"\naperture = 256\n",
    )
    .unwrap();
    dir
}

/// A `dram` with a transfer-level port gets `hns::xfer2axi` in front of the
/// same AXI4 path an AXI4 DUT would use. The adapter is on the DUT reset, and
/// `dut_base` is for AXI4 ports only.
#[test]
fn a_transfer_level_dram_goes_through_the_adapter() {
    let dir = dram_fixture();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk     : input  clock    ,
    i_rst     : input  reset    ,
    o_rc_valid: output logic    ,
    i_rc_ready: input  logic    ,
    o_rc_addr : output logic<32>,
    o_rc_size : output logic<16>,
    i_r_valid : input  logic    ,
    o_r_ready : output logic    ,
    i_r_data  : input  logic<64>,
    i_r_last  : input  logic    ,
    i_r_error : input  logic    ,
) {
    assign o_rc_valid = 0;
    assign o_rc_addr  = 0;
    assign o_rc_size  = 0;
    assign o_r_ready  = 1;
}
"#,
    )
    .unwrap();
    let manifest = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"dram\"\naperture = 256\nports = { rd_cmd_valid = \"o_rc_valid\", rd_cmd_ready = \"i_rc_ready\", rd_cmd_addr = \"o_rc_addr\", rd_cmd_size = \"o_rc_size\", rd_valid = \"i_r_valid\", rd_ready = \"o_r_ready\", rd_data = \"i_r_data\", rd_last = \"i_r_last\", rd_error = \"i_r_error\" }\n";
    fs::write(dir.path().join("Harness.toml"), manifest).unwrap();
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{value}");
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    let squashed: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        squashed.contains("instu_xfer_mem:hns::xfer2axi::<$std::axi4_pkg::<"),
        "{top}"
    );
    assert!(squashed.contains("i_rst:drst_"), "{top}");
    assert!(squashed.contains("axi:axi_mem,"), "{top}");
    assert!(squashed.contains("o_oor:t_mem_oor,"), "{top}");
    assert!(squashed.contains("o_rd_error:w_i_r_error,"), "{top}");

    fs::write(
        dir.path().join("Harness.toml"),
        format!("{manifest}dut_base = 0x1000\n"),
    )
    .unwrap();
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{value}");
    assert_eq!(
        value["error"]["code"], "harness::terminator::key_not_applicable",
        "{value}"
    );
}

/// A clock only the memory controller takes has no DUT port, so `check` names
/// what it is for.
#[test]
fn check_names_the_clocks_of_the_memory_controller() {
    let dir = dram_fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["check", "--target", "digilent/arty-a7-35"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stdout = tight(&String::from_utf8_lossy(&output.stdout));
    assert!(
        stdout.contains("ok clock memory controller system clock"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ok clock memory controller reference clock"),
        "{stdout}"
    );
}

/// The simulation stand-in does not take the real `depth`.
///
/// For `dram`, `depth` is how much of the chip is shown as a region, and can be
/// 256 MB. A stand-in that large does not start in the simulator (Veryl's
/// evaluation limit). Synthesis must keep the real size. Both are checked.
#[test]
fn the_simulation_stand_in_for_dram_does_not_carry_the_whole_chip() {
    let dir = dram_fixture();

    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args([
            "gen",
            "--target",
            "xilinx/vcu118",
            "--transport",
            "jtag",
            "-o",
            "hns",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The formatter aligns parameter lists, so compare without spaces.
    let squeeze = |s: &str| s.replace(' ', "");
    let sim = fs::read_to_string(dir.path().join("hns").join("src").join("sim.veryl")).unwrap();
    // The stand-in covers only the start, and the output says how much of it.
    assert!(squeeze(&sim).contains("DEPTH:4096"), "{sim}");
    assert!(
        sim.contains("stands in for the controller: the first 4096 entries of 67108864"),
        "{sim}"
    );
    assert!(!squeeze(&sim).contains("DEPTH:67108864"), "{sim}");

    // Synthesis uses the real controller, so the stand-in size does not appear.
    let top = fs::read_to_string(dir.path().join("hns").join("src").join("top.veryl")).unwrap();
    assert!(!squeeze(&top).contains("DEPTH:4096"), "{top}");
    assert!(top.contains("c0_ddr4_adr"), "{top}");

    // Only the pins of the controller clock are set here. The DDR4 IP sets the
    // period in its own XDC, and setting it here overrides that
    // (CRITICAL WARNING 18-1056).
    let board = fs::read_to_string(dir.path().join("hns/syn/board.xdc")).unwrap();
    assert!(board.contains("PACKAGE_PIN E12"), "{board}");
    assert!(board.contains("get_ports { i_mig_clk_p }"), "{board}");
    assert!(!board.contains("create_clock"), "{board}");
}

/// A Zynq PS's memory: the PS7 and the AXI3 converter sit on the harness
/// clock, with no crossing, the window is set to the PS address `base`, and
/// the PS setup file goes beside the bitstream and into `make zip`.
#[test]
fn a_ps7_memory_goes_through_hp0_on_the_harness_clock() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    mem  : modport $std::axi4_if::<$std::axi4_pkg::<28, 4, 8, 1, 1, 1, 1, 1>>::master,
) {
    // Tie every master output. `veryl check` on the output analyzes the DUT
    // too, and an unassigned-signal warning fails it.
    always_comb {
        mem.awvalid = 0;
        mem.awaddr = 0;
        mem.awsize = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_1;
        mem.awburst = $std::axi4_config::axburst_variants::FIXED_BURST;
        mem.awcache = 0;
        mem.awprot = 0;
        mem.awid = 0;
        mem.awlen = 0;
        mem.awlock = 0;
        mem.awqos = 0;
        mem.awregion = 0;
        mem.awuser = 0;
        mem.wvalid = 0;
        mem.wlast = 0;
        mem.wdata = 0;
        mem.wstrb = 0;
        mem.wuser = 0;
        mem.bready = 0;
        mem.arvalid = 0;
        mem.araddr = 0;
        mem.arsize = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_1;
        mem.arburst = $std::axi4_config::axburst_variants::FIXED_BURST;
        mem.arcache = 0;
        mem.arprot = 0;
        mem.arid = 0;
        mem.arlen = 0;
        mem.arlock = 0;
        mem.arqos = 0;
        mem.arregion = 0;
        mem.aruser = 0;
        mem.rready = 0;
    }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"dram\"\ndepth = \"64M\"\naperture = 256\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "digilent/pynq-z1"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the PS7 harness does not check:\n{why}");
    }
    let hns = dir.path().join("hns");
    let read = |path: &str| fs::read_to_string(hns.join(path)).unwrap();
    let top = read("src/top.veryl");
    assert!(top.contains("inst u_ps7_mem: $sv::hns_ps7"), "{top}");
    assert!(top.contains("inst u_pc_mem: $sv::hns_axi_pc"), "{top}");
    // 256 MB from 0x1000_0000: the high address bits are set.
    assert!(
        tight(&top).contains("{4'h1, saxi_mem.awaddr[27:0]}")
            || tight(&top).contains("{4'h1, waxi_mem.awaddr[27:0]}"),
        "{top}"
    );
    // No controller clock, so nothing crosses.
    assert!(!top.contains("u_cdc_mem"), "{top}");
    assert!(!top.contains("i_mig_clk"), "{top}");
    assert!(!read("syn/harness.xdc").contains("u_cdc_mem"));
    assert!(read("syn/ps7.tcl").contains("processing_system7"));
    assert!(read("syn/ps7_preset.tcl").contains("CONFIG.PCW_UIPARAM_DDR_PARTNO"));
    let ip = read("syn/ip.tcl");
    assert!(has_command(&ip, "source ps7.tcl"), "{ip}");
    assert!(!has_command(&ip, "source mig.tcl"), "{ip}");
    assert!(ip.contains("ps7_init.tcl"), "{ip}");
    assert!(read("syn/Makefile").contains("output/ps7_init.tcl"));
    assert!(read("regs.md").contains("the PS is set up"));
}

/// A PCIe design with `dram` gets a path where the card is the requester.
///
/// Reads through the window cannot go below 1.30 us per word, so to go faster
/// the card must write host memory itself. The `dma_*` registers and the
/// hardware (`hns::dma_gate` / `hns::dma_wr`) always come as a pair.
#[test]
fn a_pcie_design_with_a_controller_gets_a_requester() {
    let dir = tempfile::tempdir().unwrap();
    // `hns` is a path dependency. Otherwise the output has the default git
    // line, and `veryl check` below tries to clone it.
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    i_clk: input clock,
    i_rst: input reset,
    mem  : modport $std::axi4_if::<$std::axi4_pkg::<28, 4, 8, 1, 1, 1, 1, 1>>::master,
) {
    // Tie every master output. `veryl check` on the output analyzes the DUT
    // too, and an unassigned-signal warning fails it.
    always_comb {
        mem.awvalid = 0;
        mem.awaddr = 0;
        mem.awsize = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_1;
        mem.awburst = $std::axi4_config::axburst_variants::FIXED_BURST;
        mem.awcache = 0;
        mem.awprot = 0;
        mem.awid = 0;
        mem.awlen = 0;
        mem.awlock = 0;
        mem.awqos = 0;
        mem.awregion = 0;
        mem.awuser = 0;
        mem.wvalid = 0;
        mem.wlast = 0;
        mem.wdata = 0;
        mem.wstrb = 0;
        mem.wuser = 0;
        mem.bready = 0;
        mem.arvalid = 0;
        mem.araddr = 0;
        mem.arsize = $std::axi4_config::axsize_variants::BYTES_PER_TRANSFER_1;
        mem.arburst = $std::axi4_config::axburst_variants::FIXED_BURST;
        mem.arcache = 0;
        mem.arprot = 0;
        mem.arid = 0;
        mem.arlen = 0;
        mem.arlock = 0;
        mem.arqos = 0;
        mem.arregion = 0;
        mem.aruser = 0;
        mem.rready = 0;
    }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"dram\"\ndepth = \"64M\"\naperture = 256\n\n[pcie]\nbar_bytes = 8192\n",
    )
    .unwrap();

    let run = |transport: &str, out_dir: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args([
                "gen",
                "--target",
                "xilinx/vcu118",
                "--transport",
                transport,
                "-o",
                out_dir,
            ])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run("pcie", "hns");
    // The output passes `veryl check` as is. gen builds many wires around the
    // DMA engine, and a wire used before its declaration would otherwise show
    // up only in synthesis.
    if let Err(why) = common::veryl_check(&dir.path().join("hns")) {
        panic!("the PCIe harness with a requester does not check:\n{why}");
    }
    let top = fs::read_to_string(dir.path().join("hns").join("src").join("top.veryl")).unwrap();
    // The gate, the borrowed DMA engines, and the only crossings.
    assert!(top.contains("inst u_dma_gate: hns::dma_gate"), "{top}");
    assert!(top.contains("inst u_dma_wr: hns::dma_wr"), "{top}");
    assert!(top.contains("inst u_dma_rd: hns::dma_rd"), "{top}");
    assert!(top.contains("inst u_rq_cdc: hns::tlp_cdc"), "{top}");
    assert!(top.contains("inst u_rc_cdc: hns::tlp_cdc"), "{top}");
    // Arbitration is on the wide side. The DMA engine's 256 bits are narrowed
    // to the controller width first (`hns::axi_dw` only widens).
    assert!(top.contains("inst u_ddw_mem: hns::axi_dw"), "{top}");
    assert!(top.contains("inst u_drr_mem: hns::axi_rr"), "{top}");
    // RQ is not tied to 0, and RC is not dropped.
    assert!(!top.contains("i_rq_tvalid : 0"), "{top}");
    assert!(!top.contains("i_rc_tready : 1"), "{top}");

    // `go` does not hold its value. A held register would keep issuing
    // descriptors after one write.
    let csr = fs::read_to_string(dir.path().join("hns").join("src").join("csr.veryl")).unwrap();
    assert!(!csr.contains("reg_dma_go"), "{csr}");
    assert!(csr.contains("assign o_dma_go = i_we &&"), "{csr}");

    let map: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join("hns").join("regs.json")).unwrap(),
    )
    .unwrap();
    let names: Vec<String> = map["registers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.iter().any(|n| n == "dma_base"), "{names:?}");
    assert!(names.iter().any(|n| n == "dma_dir"), "{names:?}");
    assert!(names.iter().any(|n| n == "dma_mrrs"), "{names:?}");
    // Which memory the DMA engine reaches. The host must not use the DMA
    // engine for another bundle, or it reads and writes the wrong memory.
    assert_eq!(map["pcie"]["requester"], "mem", "{map}");
    // Count what is lost silently: RQ TLPs dropped by the hard block, and
    // completions dropped by the borrowed read engine.
    assert!(names.iter().any(|n| n == "dma_rq_drops"), "{names:?}");
    assert!(names.iter().any(|n| n == "dma_rc_cor"), "{names:?}");
    assert!(names.iter().any(|n| n == "dma_rc_uncor"), "{names:?}");
    assert!(
        top.split_whitespace()
            .collect::<String>()
            .contains("o_rq_drops_gray:pcie_rq_drops_gray"),
        "{top}"
    );
    assert!(
        top.contains("inst u_rqdrop_sync: $std::synchronizer_basic"),
        "{top}"
    );
    // A whole TLP is buffered before it is sent. Dropping `tvalid` in the
    // middle makes the TLP nullified.
    assert!(top.contains("inst u_rq_hold: hns::tlp_hold"), "{top}");
    assert!(
        top.contains("inst u_rqgap_sync: $std::synchronizer_basic"),
        "{top}"
    );
    assert!(names.iter().any(|n| n == "dma_rq_gaps"), "{names:?}");
    // The formatter aligns before `:`, so remove whitespace.
    let flat: String = top.split_whitespace().collect();
    assert!(flat.contains("o_cor_count:t_dma_rc_cor,"), "{top}");
    // Crossings are constrained, not cut: the counter synchronizers and the
    // `tlp_cdc` reset synchronizers.
    let xdc = fs::read_to_string(dir.path().join("hns").join("syn").join("harness.xdc")).unwrap();
    assert!(xdc.contains("*u_rqdrop_sync/*rg_reg*"), "{xdc}");
    assert!(xdc.contains("*u_rqgap_sync/*rg_reg*"), "{xdc}");
    assert!(xdc.contains("*u_pcie/mps_reg_1_reg*"), "{xdc}");
    assert!(xdc.contains("*u_pcie/mrrs_reg_1_reg*"), "{xdc}");
    assert!(
        xdc.contains("*u_rq_cdc/u_fifo/u_reset_sync/*rg_reg*"),
        "{xdc}"
    );
    assert!(
        xdc.contains("*u_rc_cdc/u_fifo/u_reset_sync/*rg_reg*"),
        "{xdc}"
    );
    // In the TLP FIFOs only the paths that cross are bounded; the whole
    // hierarchy is bounded only in the borrowed `axil_cdc`.
    for cdc in ["u_rq_cdc", "u_rc_cdc"] {
        assert!(
            xdc.contains(&format!("*{cdc}/*u_synchronizer_*rg_reg*")),
            "{xdc}"
        );
        assert!(xdc.contains(&format!("*{cdc}/*ram_reg*")), "{xdc}");
        assert!(xdc.contains(&format!("*{cdc}/*q_reg*")), "{xdc}");
    }
    assert_eq!(
        xdc.matches("-from $hns_cdc -to $hns_cdc ").count(),
        1,
        "{xdc}"
    );
    // The harness's side of the hard block is kept in its SLR.
    let pcie = fs::read_to_string(dir.path().join("hns").join("syn").join("pcie.xdc")).unwrap();
    assert!(pcie.contains("create_pblock hns_pcie"), "{pcie}");
    assert!(pcie.contains("u_rc_cdc}"), "{pcie}");

    // JTAG gets none of this: the card has no host memory to write to.
    run("jtag", "hnsj");
    let jtag = fs::read_to_string(dir.path().join("hnsj").join("src").join("top.veryl")).unwrap();
    assert!(!jtag.contains("dma_gate"), "{jtag}");

    // With `dut_base` the bundle also has a range check. Its interface and
    // the arbiter's once had the same name, which `veryl check` rejects.
    fs::write(
        dir.path().join("Harness.toml"),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"dram\"\ndepth = \"16M\"\naperture = 256\ndut_base = 0x400_0000\n\n[pcie]\nbar_bytes = 8192\n",
    )
    .unwrap();
    run("pcie", "based");
    if let Err(why) = common::veryl_check(&dir.path().join("based")) {
        panic!("the PCIe harness with a requester and dut_base does not check:\n{why}");
    }
}

/// The window watchdog limit is computed from the clock.
///
/// A fixed cycle count would be too long in real time on a slow clock, so the
/// PCIe completion timeout fires first. On a fast clock it would be too short
/// and cut normal accesses. Two clocks are tested, so a constant cannot pass.
#[test]
fn the_window_timeout_comes_from_the_clock() {
    for (mhz, cycles) in [(200, "2000"), (50, "500")] {
        let dir = fixture(
            &veryl_toml(),
            &format!(
                "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = {mhz}\n\n\
                 [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n"
            ),
        );
        let out = run_gen(&dir, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
        // The formatter aligns parameter names, so remove spaces.
        assert!(
            top.replace(' ', "").contains(&format!("TIMEOUT:{cycles},")),
            "{mhz} MHz should give TIMEOUT: {cycles} (10 us):\n{top}"
        );
    }
}

/// A slave that answers later than the default states how long the window
/// waits, in cycles of its clock, and the window waits for the longest. The
/// host masters hear when the window gives a read up, so a late answer is not
/// taken for the next read.
#[test]
fn a_bundle_timeout_lengthens_the_window_wait() {
    let gen_top = |harness: &str| {
        let dir = axi_slave_fixture(harness, 12, "slave");
        let output = run_gen(&dir, &[]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
        top.chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
    };
    let top = gen_top(&format!("{AXI_SLAVE_HARNESS_TOML}timeout = 8192\n"));
    assert!(top.contains("TIMEOUT:8192,"), "{top}");
    assert!(top.contains("o_rd_abort:bus_rd_abort,"), "{top}");
    assert!(top.contains("i_rd_abort:bus_rd_abort,"), "{top}");
    // Shorter than the default (10 us at 200 MHz): the default stays.
    let top = gen_top(&format!("{AXI_SLAVE_HARNESS_TOML}timeout = 100\n"));
    assert!(top.contains("TIMEOUT:2000,"), "{top}");

    // Only a slave with a handshake waits.
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\ntimeout = 100\n",
    );
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{value}");
    assert_eq!(
        value["error"]["code"], "harness::terminator::key_not_applicable",
        "{value}"
    );
}

/// Over PCIe, a wait past the shortest completion timeout (50 us) is warned
/// about, not refused.
#[test]
fn a_timeout_past_the_pcie_completion_timeout_is_warned_about() {
    let warnings = |timeout: u32| {
        let dir = axi_slave_fixture(
            &format!("{AXI_SLAVE_HARNESS_TOML}timeout = {timeout}\n\n[pcie]\nbar_bytes = 8192\n"),
            12,
            "slave",
        );
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args([
                "gen",
                "--target",
                "xilinx/vcu118",
                "--transport",
                "pcie",
                "--json",
            ])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{value}");
        // Left out when there are none.
        value["warnings"].as_array().cloned().unwrap_or_default()
    };
    // 8192 cycles at 200 MHz: 41 us.
    assert!(warnings(8192).is_empty());
    // 20000 cycles: 100 us.
    let items = warnings(20000);
    let item = items
        .iter()
        .find(|w| w["id"] == "window_timeout_over_pcie_cto")
        .unwrap_or_else(|| panic!("{items:?}"));
    let what = item["what"].as_str().unwrap();
    assert!(what.contains("[bundle.csr]"), "{what}");
    assert!(what.contains("lspci"), "{what}");
}

/// The host can read the timeout count. `SLVERR` does not reach the host over
/// PCIe, so this is the only way to know that a read got no answer.
#[test]
fn the_map_publishes_the_timeout_counter() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let out = run_gen(&dir, &[]);
    assert_eq!(out.status.code(), Some(0));

    let value: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join("hns").join("regs.json")).unwrap(),
    )
    .unwrap();
    let register = value["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "harness_timeout")
        .expect("regs.json should publish harness_timeout");
    // A read returns the count; a write clears it. Without a clear, every read
    // after the first timeout is non-zero, and a new timeout cannot be seen.
    assert_eq!(register["access"], "rw");

    // The window drives the count on a wire. It is not a constant, so unlike
    // the identity header it has no value.
    assert!(register.get("value").is_none() || register["value"].is_null());

    // The register does not store the written value. The write goes to the
    // window as a pulse.
    let csr = fs::read_to_string(dir.path().join("hns/src/csr.veryl")).unwrap();
    assert!(
        csr.contains("o_clear_timeouts"),
        "the write should reach the window as a pulse:\n{csr}"
    );
    assert!(
        !csr.contains("reg_harness_timeout"),
        "the count lives in hns::axil, not in a CSR register:\n{csr}"
    );
}

/// Only a PCIe design has the PCI identity in `regs.json`.
///
/// The host uses it to find the card, and the BAR size to catch the wrong
/// card. In a JTAG design, the host would look for a device that is not there.
#[test]
fn the_map_carries_the_pcie_identity_only_when_there_is_one() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let out = run_gen(&dir, &[]);
    assert_eq!(out.status.code(), Some(0));
    let jtag: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join("hns").join("regs.json")).unwrap(),
    )
    .unwrap();
    assert!(
        jtag.get("pcie").is_none(),
        "a jtag design should not name a PCI device: {jtag}"
    );

    // With PCIe, the map has the same values that were given to the IP.
    let dir = fixture(
        &veryl_toml(),
        &format!(
            "{HARNESS_TOML}\n[pcie]\nvendor_id = 0x10ee\ndevice_id = 0x903f\nbar_bytes = 8192\n"
        ),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "xilinx/vcu118", "--transport", "pcie"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pcie: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join("hns").join("regs.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pcie["pcie"]["vendor_id"], 0x10ee);
    assert_eq!(pcie["pcie"]["device_id"], 0x903f);
    assert_eq!(pcie["pcie"]["bar_bytes"], 8192);
}

/// A short target name is recorded in full. It may match two boards later.
#[test]
fn a_short_target_name_is_recorded_in_full() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "digilent/arty-a7-3"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    for file in ["harness.json", "regs.json"] {
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("hns").join(file)).unwrap())
                .unwrap();
        assert_eq!(value["target"], "digilent/arty-a7-35", "{file}");
    }
}

/// `update` repeats the generation with the recorded arguments.
///
/// If the user typed them again, a harness could be overwritten for another
/// board. The marker says only "generated", so it cannot prevent that.
#[test]
fn update_repeats_the_generation_that_made_the_directory() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));

    let record: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join("hns").join("harness.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["target"], "digilent/arty-a7-35");

    // It works with no arguments. The target comes from the record.
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .arg("update")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// With no record, `update` says what to do.
#[test]
fn update_without_a_record_says_to_generate_first() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["update", "--json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(value["error"]["code"], "harness::update::no_record");
}

/// A file that is no longer generated is removed.
///
/// The output is its own project, so a stale file goes into the build. For
/// example, a removed UART would still be there.
#[test]
fn a_file_that_is_no_longer_generated_is_removed() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    // A stale file with the marker counts as generated.
    assert_eq!(run_gen(&dir, &[]).status.code(), Some(0));
    let stale = dir.path().join("hns").join("src").join("zz_old.veryl");
    fs::write(&stale, "/// veryl-harness:generated\nmodule zz_old {}\n").unwrap();
    // A file without the marker is not touched.
    let mine = dir.path().join("hns").join("src").join("mine.veryl");
    fs::write(&mine, "module mine {}\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .arg("update")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(!stale.exists(), "a stale generated file should be removed");
    assert!(mine.exists(), "a hand-written file must be left alone");
}

/// `update` regenerates from the recorded project.
///
/// The project search starts in the current directory. Run from elsewhere with
/// `-o`, it would overwrite the harness with that directory's DUT, which
/// silently writes a different design.
#[test]
fn update_uses_the_project_it_was_generated_from() {
    let mine = fixture(&veryl_toml(), HARNESS_TOML);
    assert_eq!(run_gen(&mine, &[]).status.code(), Some(0));
    let before = fs::read_to_string(mine.path().join("hns").join("regs.json")).unwrap();

    // Update that harness from a project with a different DUT.
    let other = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [bundle.csr]\nbacking = \"reg\"\nports = [\"i_csr_wdata\"]\n\n\
         [leave_open]\nports = [\"o_csr_rdata\"]\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .arg("update")
        .arg("-o")
        .arg(mine.path().join("hns"))
        .current_dir(other.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = fs::read_to_string(mine.path().join("hns").join("regs.json")).unwrap();
    assert_eq!(
        before, after,
        "updating from another project must not rewrite this harness with that design"
    );
}

/// An output outside the project still resolves to one `hns` package.
///
/// Veryl tells dependencies apart by the written form of the path. If the DUT
/// writes a relative path and the output writes an absolute one, the package
/// comes in twice (`dependencies/hns` and `hns_0`), and the second one renames
/// modules to `hns_0_bscan`. That shows up only in synthesis, as a missing
/// module.
#[test]
fn an_out_of_tree_output_still_names_one_package() {
    // The DUT declares `hns` with a relative path, as the examples do.
    let hns = format!("{}/rtl/hns", env!("CARGO_MANIFEST_DIR"));
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let relative = pathdiff(dir.path(), std::path::Path::new(&hns));
    fs::write(
        dir.path().join("Veryl.toml"),
        format!(
            "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n\n\
             [build]\nreset_type = \"async_low\"\n\n\
             [dependencies]\nhns = {{ path = \"{relative}\" }}\n\n\
             [lint.portability]\nallow_in_dependencies = [\"multiple_assign\"]\n"
        ),
    )
    .unwrap();

    let out = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "digilent/arty-a7-35", "-o"])
        .arg(out.path().join("elsewhere"))
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let toml = fs::read_to_string(out.path().join("elsewhere/Veryl.toml")).unwrap();
    let line = toml
        .lines()
        .find(|line| line.starts_with("hns ="))
        .expect("the generated project names hns");
    // Same form: the DUT is relative, so this is relative too.
    assert!(
        !line.contains("path = \"/"),
        "the DUT declared it relative, so this must be too:\n{toml}"
    );
    // Same place: the same form pointing elsewhere would be worse.
    let written = line.split('"').nth(1).expect("a quoted path");
    let resolved = std::fs::canonicalize(out.path().join("elsewhere").join(written)).unwrap();
    assert_eq!(resolved, std::fs::canonicalize(&hns).unwrap());
}

/// The relative path from `from` to `to` (for tests).
fn pathdiff(from: &std::path::Path, to: &std::path::Path) -> String {
    let (from, to) = (
        std::fs::canonicalize(from).unwrap(),
        std::fs::canonicalize(to).unwrap(),
    );
    let common = from
        .components()
        .zip(to.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut path = std::path::PathBuf::new();
    for _ in 0..(from.components().count() - common) {
        path.push("..");
    }
    for part in to.components().skip(common) {
        path.push(part);
    }
    path.display().to_string()
}

/// The window runs on the clock of the terminated ports, not on the first
/// domain by name.
///
/// The reg bundle is in the second domain (`'b`, 50 MHz). The window timeout
/// must be counted at 50 MHz, not at the `'a` frequency (100 MHz).
#[test]
fn the_window_runs_on_the_clock_of_the_terminated_ports() {
    let dir = fixture(
        &veryl_toml(),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.ia_clk]\nfreq_mhz = 100\n\n[clock.ib_clk]\nfreq_mhz = 50\n\n[bundle.csr]\nbacking = \"reg\"\n",
    );
    fs::write(
        dir.path().join("src").join("fixture.veryl"),
        r#"
module dut_top (
    ia_clk     : input  'a clock   ,
    ia_rst     : input  'a reset   ,
    ib_clk     : input  'b clock   ,
    ib_rst     : input  'b reset   ,
    i_csr_wdata: input  'b logic<8>,
    o_csr_rdata: output 'b logic<8>,
) {
    let _unused: 'a logic = ia_clk | ia_rst;
    always_ff (ib_clk, ib_rst) {
        if_reset {
            o_csr_rdata = 0;
        } else {
            o_csr_rdata = i_csr_wdata;
        }
    }
}
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "digilent/arty-a7-35"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    // 10 us at 50 MHz. At 100 MHz it would be 1000.
    assert!(top.contains("TIMEOUT : 500,"), "{top}");
    assert!(top.contains("i_clk : clk_b ,"), "{top}");
    assert!(!top.contains("i_clk : clk_a"), "{top}");
}

/// One pin never gets two drivers. If `[heartbeat]` and `[pin]` take the same
/// resource, or make the same top port name (`o_<resource>` and the DUT port
/// name), gen refuses before generation. Otherwise only Vivado would fail.
#[test]
fn a_heartbeat_does_not_share_a_pin_or_a_port_name_with_pin() {
    const DUT: &str = r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
    o_uart_tx  : output logic   ,
) {
    always_ff {
        if_reset {
            o_csr_rdata = 0;
            o_uart_tx   = 0;
        } else {
            o_csr_rdata = i_csr_wdata;
            o_uart_tx   = i_csr_wdata[0];
        }
    }
}
"#;
    let head = "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n\
                [heartbeat]\npin = \"uart_tx\"\n\n\
                [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n\n";
    for (pin, patch, code) in [
        ("uart_tx", None, "harness::heartbeat::pin_resource_taken"),
        (
            "led0",
            Some("[pins.led0]\npin = \"H5\"\nstandard = \"LVCMOS33\"\ndirection = \"output\"\n"),
            "harness::heartbeat::port_name_taken",
        ),
    ] {
        let dir = fixture(
            &veryl_toml(),
            &format!("{head}[pin]\no_uart_tx = \"{pin}\"\n"),
        );
        fs::write(dir.path().join("src").join("fixture.veryl"), DUT).unwrap();
        let mut args = vec!["--json".to_string()];
        if let Some(patch) = patch {
            let path = dir.path().join("led.toml");
            fs::write(&path, patch).unwrap();
            args.push("--target-patch".to_string());
            args.push(path.to_string_lossy().to_string());
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_gen(&dir, &args);
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1), "{value:#}");
        assert_eq!(value["error"]["code"], code, "{value:#}");
        assert!(
            !dir.path().join("hns").exists(),
            "nothing should be written"
        );
    }
}

/// A PCIe link whose stream width and user clock are unknown is refused, not
/// given a default. `check --target` stops for the same reason.
#[test]
fn a_pcie_link_the_generator_does_not_know_is_refused() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let patch = dir.path().join("x1.toml");
    fs::write(
        &patch,
        "[pcie]\nlanes = 1\nrx_p = [\"AA4\"]\ntx_p = [\"Y7\"]\n",
    )
    .unwrap();
    for command in ["gen", "check"] {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args([
                command,
                "--json",
                "--target",
                "xilinx/vcu118",
                "--transport",
                "pcie",
            ])
            .arg("--target-patch")
            .arg(&patch)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{command}: {value:#}");
        assert_eq!(
            value["error"]["code"], "harness::plan::pcie_link_unsupported",
            "{command}: {value:#}"
        );
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("gen3 x1"),
            "{value:#}"
        );
    }
    assert!(
        !dir.path().join("hns").exists(),
        "nothing should be written"
    );
}

/// A map made with `--target-file` does not record the description's path.
///
/// A path depends on the machine, and the file can change after generation
/// without notice. The map records only that the target came from a file, in
/// `target_source`, and `hio` then asks for `--target-file` (see
/// `a_map_from_a_target_file_asks_for_the_file` in `crates/host`).
#[test]
fn a_map_from_a_target_file_records_the_origin_but_not_the_path() {
    let arty = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/targets/targets/digilent/arty-a7-35/default.toml"
    );
    for (args, target, source) in [
        (vec!["--target-file", arty], None, "file"),
        (
            vec!["--target", "digilent/arty-a7-35"],
            Some("digilent/arty-a7-35"),
            "name",
        ),
    ] {
        let dir = fixture(&veryl_toml(), HARNESS_TOML);
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .arg("gen")
            .args(&args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let map: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
                .unwrap();
        assert_eq!(map["target"].as_str(), target, "{args:?}: {map:#}");
        assert_eq!(map["target_source"], source, "{args:?}: {map:#}");
        // The reader can parse it: `hns-regs` defines the contract.
        let parsed: hns_regs::RegisterMap =
            serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
                .unwrap();
        assert_eq!(parsed.target_source.as_deref(), Some(source));
    }
}

/// `gen --json` also says what was checked. `gen` goes through the same entry
/// as `check --target`, so it gives the same `checked` / `not_checked` lists.
#[test]
fn gen_json_says_what_was_checked() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let output = run_gen(&dir, &["--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{value:#}");
    let ids = |key: &str| -> Vec<String> {
        value[key]
            .as_array()
            .unwrap_or_else(|| panic!("no {key}: {value:#}"))
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(
        ids("checked").contains(&"generatable".to_string()),
        "{value:#}"
    );
    assert!(!ids("not_checked").is_empty(), "{value:#}");
}

/// Generating for jtag after pcie removes the borrowed Verilog in `vendor/`.
/// Borrowed files cannot carry the marker. If they stayed, `synth.tcl` would
/// pick up `../vendor/*.v` and put unused PCIe Verilog into synthesis.
#[test]
fn switching_from_pcie_to_jtag_removes_the_borrowed_verilog() {
    let dir = fixture(&veryl_toml(), HARNESS_TOML);
    let generate = |transport: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args(["gen", "--target", "xilinx/vcu118", "--transport", transport])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{transport}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let vendor = dir.path().join("hns/vendor");
    let stdout = generate("pcie");
    assert!(
        fs::read_dir(&vendor).unwrap().count() > 0,
        "pcie writes the borrowed Verilog"
    );
    // Both windows are named: the JTAG one is in every harness.
    assert!(stdout.contains("BSCANE2"), "{stdout}");
    assert!(stdout.contains("hio)\" -p id"), "{stdout}");
    // A user file outside `vendor/` is not touched.
    fs::write(dir.path().join("hns/mine.txt"), "keep\n").unwrap();

    let stdout = generate("jtag");
    assert!(stdout.contains("BSCANE2"), "{stdout}");
    assert!(!stdout.contains("PCIe BAR"), "{stdout}");
    let left: Vec<_> = fs::read_dir(&vendor)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "left behind: {left:?}");
    assert!(dir.path().join("hns/mine.txt").exists());
}

/// A DUT with an interrupt line beside the CSR. `o_irq` follows bit 0 of
/// what the host wrote.
const IRQ_DUT: &str = r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
    o_irq      : output logic   ,
    o_irqs     : output logic<2>,
) {
    always_ff {
        if_reset {
            o_csr_rdata = 0;
        } else {
            o_csr_rdata = i_csr_wdata;
        }
    }
    assign o_irq  = o_csr_rdata[0];
    assign o_irqs = o_csr_rdata[2:1];
}
"#;

fn irq_fixture(bundles: &str) -> tempfile::TempDir {
    let harness_toml = format!(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\nports = [\"i_csr_wdata\", \"o_csr_rdata\"]\n\n{bundles}"
    );
    let dir = fixture(&veryl_toml(), &harness_toml);
    fs::write(dir.path().join("src").join("fixture.veryl"), IRQ_DUT).unwrap();
    dir
}

fn gen_pcie(dir: &tempfile::TempDir, target: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", target, "--transport", "pcie"])
        .current_dir(dir.path())
        .output()
        .unwrap()
}

/// A `host_irq` line reaches the PCIe wrapper, the IP gets INTA, and the
/// window shows the level. Without one the IP has no interrupt pin, on both
/// IPs (the PCIE3 one would default to INTA).
#[test]
fn a_host_irq_line_becomes_inta() {
    const IRQ: &str = "[bundle.irq]\nbacking = \"host_irq\"\nports = [\"o_irq\"]\n\n\
                       [leave_open]\nports = [\"o_irqs\"]\n";
    for target in ["xilinx/vcu118", "xilinx/kcu105:dr"] {
        let dir = irq_fixture(IRQ);
        let out = gen_pcie(&dir, target);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
        assert!(top.contains("i_intx : pcie_intx ,"), "{top}");
        assert!(top.contains("assign pcie_intx = w_o_irq;"), "{top}");
        assert!(top.contains("assign t_irq_irq_level = w_o_irq;"), "{top}");
        let tcl = fs::read_to_string(dir.path().join("hns/syn/pcie.tcl")).unwrap();
        assert!(tcl.contains("CONFIG.PF0_INTERRUPT_PIN {INTA}"), "{tcl}");
        let xdc = fs::read_to_string(dir.path().join("hns/syn/harness.xdc")).unwrap();
        assert!(xdc.contains("*u_pcie/intx_meta_reg"), "{xdc}");
        let regs: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("hns/regs.json")).unwrap())
                .unwrap();
        let level = regs["registers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "irq_level")
            .unwrap_or_else(|| panic!("no irq_level\n{regs}"));
        assert_eq!(level["access"], "ro");
        assert_eq!(level["width"], 1);
        common::veryl_check(&dir.path().join("hns")).unwrap();

        let plain = irq_fixture("[leave_open]\nports = [\"o_irq\", \"o_irqs\"]\n");
        let out = gen_pcie(&plain, target);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let top = tight(&fs::read_to_string(plain.path().join("hns/src/top.veryl")).unwrap());
        assert!(top.contains("assign pcie_intx = 0;"), "{top}");
        let tcl = fs::read_to_string(plain.path().join("hns/syn/pcie.tcl")).unwrap();
        assert!(tcl.contains("CONFIG.PF0_INTERRUPT_PIN {NONE}"), "{tcl}");
    }
}

/// INTx is one 1-bit line, and the card has one pin.
#[test]
fn a_host_irq_that_is_not_one_line_is_refused() {
    for (bundles, want) in [
        (
            "[bundle.irq]\nbacking = \"host_irq\"\nports = [\"o_irqs\"]\n\n[leave_open]\nports = [\"o_irq\"]\n",
            "`o_irqs` 2 bits wide",
        ),
        (
            "[bundle.irq]\nbacking = \"host_irq\"\nports = [\"o_irq\"]\n\n\
             [bundle.more]\nbacking = \"host_irq\"\nports = [\"o_irqs\"]\n",
            "are both host_irq",
        ),
    ] {
        let dir = irq_fixture(bundles);
        let out = gen_pcie(&dir, "xilinx/vcu118");
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(want), "{stderr}");
    }
    // JTAG has no way to interrupt the host.
    let dir = irq_fixture(
        "[bundle.irq]\nbacking = \"host_irq\"\nports = [\"o_irq\"]\n\n[leave_open]\nports = [\"o_irqs\"]\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "xilinx/vcu118", "--transport", "jtag"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("host_irq"), "{stderr}");
}

/// A count is one output of up to 16 bits: one number each cycle.
#[test]
fn a_count_that_is_not_one_output_is_refused() {
    let dir = irq_fixture("[bundle.n]\nbacking = \"count\"\nports = [\"o_irq\", \"o_irqs\"]\n");
    let out = gen_pcie(&dir, "xilinx/vcu118");
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("is a count with 2 ports"), "{stderr}");

    // One output of 2 bits is a count, and the harness builds.
    let dir = irq_fixture(
        "[bundle.n]\nbacking = \"count\"\nports = [\"o_irqs\"]\n\n[leave_open]\nports = [\"o_irq\"]\n",
    );
    let out = gen_pcie(&dir, "xilinx/vcu118");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    assert!(top.contains("inst u_count_n: hns::count"), "{top}");
    common::veryl_check(&dir.path().join("hns")).unwrap();
}

/// PERST# holds the DUT in reset, through the same fence as `dut_reset`,
/// unless `[pcie] perst_resets_dut = false`.
#[test]
fn perst_resets_the_dut_unless_the_manifest_says_not() {
    const OPEN: &str = "[leave_open]\nports = [\"o_irq\", \"o_irqs\"]\n";
    for target in ["xilinx/vcu118", "xilinx/kcu105:dr"] {
        let dir = irq_fixture(OPEN);
        let out = gen_pcie(&dir, target);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
        assert!(top.contains("o_perst : pcie_perst ,"), "{top}");
        assert!(top.contains("i_hold : t_dut_reset | pcie_perst,"), "{top}");
        common::veryl_check(&dir.path().join("hns")).unwrap();

        let off = irq_fixture(&format!("{OPEN}\n[pcie]\nperst_resets_dut = false\n"));
        let out = gen_pcie(&off, target);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let top = tight(&fs::read_to_string(off.path().join("hns/src/top.veryl")).unwrap());
        assert!(top.contains("o_perst : _ ,"), "{top}");
        assert!(top.contains("i_hold : t_dut_reset,"), "{top}");
        assert!(!top.contains("pcie_perst"), "{top}");
    }
}

/// On PCIe the window counts the TLPs that reach it and the completions it
/// sends, and the host reads the counts like any register. `hns_sim` has no
/// PCIe, so its counts read 0.
#[test]
fn the_pcie_window_counts_its_tlps() {
    const OPEN: &str = "[leave_open]\nports = [\"o_irq\", \"o_irqs\"]\n";
    let flat = |text: &str| text.split_whitespace().collect::<String>();
    for target in ["xilinx/vcu118", "xilinx/kcu105:dr"] {
        let dir = irq_fixture(OPEN);
        let out = gen_pcie(&dir, target);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let hns = dir.path().join("hns");
        let regs: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(hns.join("regs.json")).unwrap()).unwrap();
        let top = flat(&fs::read_to_string(hns.join("src/top.veryl")).unwrap());
        let sim = flat(&fs::read_to_string(hns.join("src/sim.veryl")).unwrap());
        for (name, port) in [
            ("pcie_mrd", "o_mrd_gray"),
            ("pcie_mwr", "o_mwr_gray"),
            ("pcie_other", "o_other_gray"),
            ("pcie_mwr_dropped", "o_mwr_dropped_gray"),
            ("pcie_cpl_sc", "o_cpl_sc_gray"),
            ("pcie_cpl_ur", "o_cpl_ur_gray"),
            ("pcie_cpl_ca", "o_cpl_ca_gray"),
        ] {
            let reg = regs["registers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == name)
                .unwrap_or_else(|| panic!("{target}: no {name}\n{regs}"));
            assert_eq!(reg["access"], "ro", "{target}: {name}");
            assert_eq!(reg["width"], 32, "{target}: {name}");
            // Counted by `hns::tlp_count`, then to the window clock.
            assert!(
                top.contains(&format!("{port}:tlp_{name}_gray,")),
                "{target}: {top}"
            );
            assert!(
                top.contains(&format!("i_d:tlp_{name}_gray,o_d:tlp_{name}_sync,")),
                "{target}: {top}"
            );
            assert!(
                top.contains(&format!("assignt_{name}=tlp_{name};")),
                "{target}: {top}"
            );
            assert!(
                sim.contains(&format!("assignt_{name}=0;")),
                "{target}: {sim}"
            );
        }
        assert!(
            top.contains("instu_tlp_count:hns::tlp_count("),
            "{target}: {top}"
        );
        assert!(top.contains("o_cq_type:pcie_cq_type,"), "{target}: {top}");
        assert!(top.contains("i_cq_type:pcie_cq_type,"), "{target}: {top}");
        // Each crossing into the window clock is bounded, not cut.
        let xdc = fs::read_to_string(hns.join("syn/harness.xdc")).unwrap();
        for sync in ["u_tlp_mrd_sync", "u_tlp_cpl_ca_sync"] {
            assert!(
                xdc.contains(&format!("*{sync}/*rg_reg*")),
                "{target}: {xdc}"
            );
        }
        let md = fs::read_to_string(hns.join("regs.md")).unwrap();
        assert!(
            md.contains("a read longer than one dword gets one"),
            "{target}: {md}"
        );
        common::veryl_check(&hns).unwrap();
    }

    // Not on JTAG: there is no PCIe block to count at.
    let dir = irq_fixture(OPEN);
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "xilinx/vcu118"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let regs = fs::read_to_string(dir.path().join("hns/regs.json")).unwrap();
    assert!(!regs.contains("pcie_mrd"), "{regs}");
    let top = fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap();
    assert!(!top.contains("tlp_count"), "{top}");
}

const FLR_DUT: &str = r#"
module dut_top (
    i_clk      : input  clock   ,
    i_rst      : input  reset   ,
    i_csr_wdata: input  logic<8>,
    o_csr_rdata: output logic<8>,
    i_flr      : input  logic   ,
    i_flrs     : input  logic<2>,
    o_flr_done : output logic   ,
) {
    always_ff {
        if_reset {
            o_csr_rdata = 0;
            o_flr_done  = 0;
        } else {
            o_csr_rdata = i_csr_wdata ^ {6'b0, i_flrs};
            o_flr_done  = i_flr;
        }
    }
}
"#;

fn flr_fixture(bundles: &str) -> tempfile::TempDir {
    let harness_toml = format!(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n\n\
         [bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\nports = [\"i_csr_wdata\", \"o_csr_rdata\"]\n\n{bundles}"
    );
    let dir = fixture(&veryl_toml(), &harness_toml);
    fs::write(dir.path().join("src").join("fixture.veryl"), FLR_DUT).unwrap();
    dir
}

/// A `pcie_flr` bundle turns on FLR in the IP and connects the request to
/// the DUT through `hns::flr_ctl`, with or without the DUT's answer.
#[test]
fn a_pcie_flr_reaches_the_dut() {
    for target in ["xilinx/vcu118", "xilinx/kcu105:dr"] {
        for (ports, rest, use_done) in [
            (
                "[\"i_flr\", \"o_flr_done\"]",
                "[tie_off]\ni_flrs = 0\n",
                "true",
            ),
            (
                "[\"i_flr\"]",
                "[tie_off]\ni_flrs = 0\n\n[leave_open]\nports = [\"o_flr_done\"]\n",
                "false",
            ),
        ] {
            let dir = flr_fixture(&format!(
                "[bundle.flr]\nbacking = \"pcie_flr\"\nports = {ports}\n\n{rest}"
            ));
            let out = gen_pcie(&dir, target);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{target}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            // The formatter aligns the commas, so drop the padding.
            let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap())
                .replace(" ,", ",");
            assert!(top.contains("inst u_flr_flr: hns::flr_ctl #("), "{top}");
            assert!(top.contains(&format!("USE_DONE: {use_done},")), "{top}");
            assert!(top.contains("o_flr : pcie_flr,"), "{top}");
            assert!(top.contains("i_flr_ack : pcie_flr_ack,"), "{top}");
            assert!(top.contains("i_req : pcie_flr,"), "{top}");
            assert!(top.contains("o_flr : w_i_flr,"), "{top}");
            let tcl = fs::read_to_string(dir.path().join("hns/syn/pcie.tcl")).unwrap();
            assert!(
                tcl.contains("CONFIG.PF0_DEV_CAP_FUNCTION_LEVEL_RESET_CAPABLE {true}"),
                "{tcl}"
            );
            let xdc = fs::read_to_string(dir.path().join("hns/syn/harness.xdc")).unwrap();
            assert!(xdc.contains("*u_pcie/flr_meta_reg"), "{xdc}");
            assert!(xdc.contains("*u_pcie/flr_ack_meta_reg"), "{xdc}");
            common::veryl_check(&dir.path().join("hns")).unwrap();
        }

        let plain = flr_fixture(
            "[tie_off]\ni_flr = 0\ni_flrs = 0\n\n[leave_open]\nports = [\"o_flr_done\"]\n",
        );
        let out = gen_pcie(&plain, target);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tcl = fs::read_to_string(plain.path().join("hns/syn/pcie.tcl")).unwrap();
        assert!(
            tcl.contains("CONFIG.PF0_DEV_CAP_FUNCTION_LEVEL_RESET_CAPABLE {false}"),
            "{tcl}"
        );
    }
}

/// The request is one 1-bit input, the answer at most one 1-bit output, and
/// there is one function.
#[test]
fn a_pcie_flr_of_the_wrong_shape_is_refused() {
    for (bundles, want) in [
        (
            "[bundle.flr]\nbacking = \"pcie_flr\"\nports = [\"i_flrs\"]\n\n[tie_off]\ni_flr = 0\n\n[leave_open]\nports = [\"o_flr_done\"]\n",
            "`i_flrs` 2 bits wide",
        ),
        (
            "[bundle.flr]\nbacking = \"pcie_flr\"\nports = [\"o_flr_done\"]\n\n[tie_off]\ni_flr = 0\ni_flrs = 0\n",
            "0 inputs and 1 outputs",
        ),
        (
            "[bundle.flr]\nbacking = \"pcie_flr\"\nports = [\"i_flr\"]\n\n\
             [bundle.more]\nbacking = \"pcie_flr\"\nports = [\"o_flr_done\"]\n\n[tie_off]\ni_flrs = 0\n",
            "are both pcie_flr",
        ),
    ] {
        let dir = flr_fixture(bundles);
        let out = gen_pcie(&dir, "xilinx/vcu118");
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(want), "{stderr}");
    }
    // Over JTAG no FLR can come.
    let dir = flr_fixture(
        "[bundle.flr]\nbacking = \"pcie_flr\"\nports = [\"i_flr\"]\n\n[tie_off]\ni_flrs = 0\n\n[leave_open]\nports = [\"o_flr_done\"]\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--target", "xilinx/vcu118", "--transport", "jtag"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("pcie_flr"), "{stderr}");
}

/// A DDR4 board without board files: the IP settings come from the
/// description, the port widths follow `ranks`, and the pin XDC beside the
/// description is copied and read by synthesis.
#[test]
fn a_ddr4_without_board_files_takes_its_pins_from_beside_the_description() {
    let dir = dram_fixture();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/targets/targets/xilinx/vcu118/default.toml");
    let text = fs::read_to_string(shipped).unwrap();
    let dram = "dram = {kind = \"ddr4\", channels = 1, gb = 16, width = 64, controller = \"ddr4\", part = \"MTA16ATF2G64HZ-2G3\", memory_type = \"SODIMMs\", data_mask = \"DM_NO_DBI\", ranks = 2, mem_clk_ps = 1600, sys_clk_ps = 9600, cas_latency = 10, cas_write_latency = 9, pins_xdc = \"ddr4.xdc\", sys_clk = \"ddr\", axi_data_bits = 512, axi_addr_bits = 34, axi_id_bits = 8, ui_clk_mhz = 156.25, row_bits = 17, bank_bits = 2, bank_group_bits = 2, sys_rst_active = \"high\"}";
    let board: String = text
        .lines()
        .map(|line| {
            if line.starts_with("dram = ") {
                dram
            } else {
                line
            }
        })
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(dir.path().join("board.toml"), board).unwrap();
    let mut xdc = String::new();
    for (port, width) in [
        ("adr", 17),
        ("ba", 2),
        ("bg", 2),
        ("cke", 2),
        ("cs_n", 2),
        ("odt", 2),
        ("ck_t", 2),
        ("ck_c", 2),
        ("dq", 64),
        ("dqs_t", 8),
        ("dqs_c", 8),
        ("dm_dbi_n", 8),
    ] {
        for i in 0..width {
            xdc.push_str(&format!(
                "set_property PACKAGE_PIN A1 [get_ports {{c0_ddr4_{port}[{i}]}}]\n"
            ));
        }
    }
    for port in ["act_n", "reset_n"] {
        xdc.push_str(&format!(
            "set_property PACKAGE_PIN A1 [get_ports c0_ddr4_{port}]\n"
        ));
    }
    fs::write(dir.path().join("ddr4.xdc"), &xdc).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--transport", "jtag", "--target-file", "board.toml"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let syn = dir.path().join("hns/syn");
    let copied = fs::read_to_string(syn.join("dram.xdc")).unwrap();
    assert!(copied.contains("c0_ddr4_cs_n[1]"), "{copied}");
    let synth = fs::read_to_string(syn.join("synth.tcl")).unwrap();
    assert!(has_command(&synth, "read_xdc dram.xdc"), "{synth}");
    let mig = fs::read_to_string(syn.join("mig.tcl")).unwrap();
    assert!(mig.contains("CONFIG.C0.DDR4_MemoryType {SODIMMs}"), "{mig}");
    assert!(mig.contains("CONFIG.C0.DDR4_DataMask {DM_NO_DBI}"), "{mig}");
    let top = tight(&fs::read_to_string(dir.path().join("hns/src/top.veryl")).unwrap());
    for port in ["cke", "cs_n", "odt", "ck_t", "ck_c"] {
        assert!(
            top.contains(&format!("c0_ddr4_{port} : output 'mig logic <2> ,")),
            "{port}: {top}"
        );
    }
}

/// An AXI4 memory of one word has no index bits. Veryl rejects the zero-width
/// index, so gen refuses it first and says what to write.
#[test]
fn an_axi4_memory_of_one_word_is_refused() {
    let dir = dram_fixture();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 100\n\n[bundle.mem]\nbacking = \"bram\"\ndepth = 1\n",
    )
    .unwrap();
    let out = run_gen(&dir, &[]);
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("depth = 1, which is not a power of two of at least 2"),
        "{stderr}"
    );
}

/// regs.md lists the regions too, in address order: they are most of the
/// window, and a fixed `window_base` is what a driver writer checks first.
#[test]
fn the_markdown_map_lists_the_regions() {
    let dir = dram_fixture();
    fs::write(dir.path().join("Veryl.toml"), veryl_toml()).unwrap();
    let toml = fs::read_to_string(dir.path().join("Harness.toml")).unwrap();
    fs::write(
        dir.path().join("Harness.toml"),
        format!("{toml}window_base = 0x200\n"),
    )
    .unwrap();
    let out = run_gen(&dir, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = tight(&fs::read_to_string(dir.path().join("hns/regs.md")).unwrap());
    assert!(
        md.contains("| `0x0200`..`0x02ff` | `mem` | memory | 256 bytes | `window_base` in Harness.toml; `dram`; window into"),
        "{md}"
    );
    assert!(md.contains("moved by `mem_base_*`"), "{md}");
}

/// A `gt` bundle with no DUT ports: gen builds the GT IP recipe, its pins, a
/// wrapper per quad, and the registers the host drives it with.
#[test]
fn a_gt_bundle_gets_the_ip_its_pins_and_its_registers() {
    let harness = format!(
        "{HARNESS_TOML}\n[bundle.p0]\nbacking = \"gt\"\nlane = \"sfp.0\"\n\n[bundle.p1]\nbacking = \"gt\"\nlane = \"sfp.1\"\n"
    );
    let dir = fixture(&veryl_toml(), &harness);
    // Test values on a board with GTH; not the board's real SFP pins.
    fs::write(
        dir.path().join("gt.toml"),
        "[gt.quad.226]\nrefclk = { index = 0, pin_p = \"P6\", freq_mhz = 156.25 }\n\n[gt.cage.sfp]\nkind = \"sfp\"\nlanes = [\n  { quad = 226, channel = \"X0Y10\", rx_p = \"T2\", tx_p = \"U4\" },\n  { quad = 226, channel = \"X0Y9\", rx_p = \"V2\", tx_p = \"W4\" },\n]\ntx_diffctrl = 12\ndrive = [{ name = \"tx_disable_b\", pin = \"AL8\", standard = \"LVCMOS18\", value = 1 }]\n",
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args([
            "gen",
            "--target",
            "xilinx/kcu105",
            "--transport",
            "jtag",
            "--target-patch",
            "gt.toml",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hns = dir.path().join("hns");
    if let Err(why) = common::veryl_check(&hns) {
        panic!("the GT harness does not check:\n{why}");
    }

    let tcl = fs::read_to_string(hns.join("syn/gt.tcl")).unwrap();
    assert!(tcl.contains("-module_name hns_gt_226"), "{tcl}");
    assert!(tcl.contains("CONFIG.preset {GTH-10GBASE-R}"), "{tcl}");
    // Raw: the GT's PRBS checker does not lock through the preset's gearbox.
    assert!(tcl.contains("CONFIG.TX_DATA_ENCODING {RAW}"), "{tcl}");
    assert!(tcl.contains("CONFIG.RX_DATA_DECODING {RAW}"), "{tcl}");
    assert!(tcl.contains("CONFIG.TX_LINE_RATE {10.3125}"), "{tcl}");
    assert!(tcl.contains("CONFIG.RX_REFCLK_FREQUENCY {156.25}"), "{tcl}");
    // Lanes in site order: the IP numbers its channels that way.
    assert!(tcl.contains("CONFIG.CHANNEL_ENABLE {X0Y9 X0Y10}"), "{tcl}");
    assert!(
        tcl.contains("CONFIG.TX_REFCLK_SOURCE {X0Y9 clk0 X0Y10 clk0}"),
        "{tcl}"
    );
    let ip = fs::read_to_string(hns.join("syn/ip.tcl")).unwrap();
    assert!(has_command(&ip, "source gt.tcl"), "{ip}");
    let synth = fs::read_to_string(hns.join("syn/synth.tcl")).unwrap();
    assert!(has_command(&synth, "read_xdc gt.xdc"), "{synth}");

    let xdc = fs::read_to_string(hns.join("syn/gt.xdc")).unwrap();
    assert!(
        xdc.contains("set_property PACKAGE_PIN P6 [get_ports { i_gt_226_refclk_p }]"),
        "{xdc}"
    );
    assert!(xdc.contains("create_clock -period 6.400"), "{xdc}");
    assert!(
        xdc.contains("set_property PACKAGE_PIN V2 [get_ports { i_gt_p1_rx_p }]"),
        "{xdc}"
    );
    // The cage's control pin, held at its level.
    assert!(
        xdc.contains(
            "set_property -dict { PACKAGE_PIN AL8 IOSTANDARD LVCMOS18 } [get_ports { o_gt_sfp_tx_disable_b }]"
        ),
        "{xdc}"
    );
    let top = fs::read_to_string(hns.join("src/top.veryl")).unwrap();
    assert!(
        top.contains("o_gt_sfp_tx_disable_b: output logic,"),
        "{top}"
    );
    assert!(
        top.contains("assign o_gt_sfp_tx_disable_b = 1'b1;"),
        "{top}"
    );

    let wrap = fs::read_to_string(hns.join("syn/hns_gt_226_wrap.v")).unwrap();
    assert!(wrap.contains("module hns_gt_226_wrap ("), "{wrap}");
    assert!(wrap.contains("input  wire gtrefclk"), "{wrap}");
    // The clock buffer is its own module, one per reference clock.
    let refclk = fs::read_to_string(hns.join("syn/hns_gt_refclk_226.v")).unwrap();
    assert!(refclk.contains("module hns_gt_refclk_226 ("), "{refclk}");
    assert!(refclk.contains("IBUFDS_GTE3"), "{refclk}");
    // Channel 0 of the IP is the lower site, p1 (X0Y9).
    assert!(wrap.contains(".gthrxp_in ({p0_rx_p, p1_rx_p})"), "{wrap}");
    assert!(wrap.contains(".txdiffctrl_in ({4'd12, 4'd12})"), "{wrap}");
    // A raw IP has no gearbox ports.
    assert!(!wrap.contains("txheader_in"), "{wrap}");
    // No comment after a declaration: a comma behind it would be lost.
    assert!(
        !wrap
            .lines()
            .any(|l| l.contains("wire ") && l.contains("//")),
        "{wrap}"
    );

    // Every crossing is bounded.
    let harness_xdc = fs::read_to_string(hns.join("syn/harness.xdc")).unwrap();
    for sync in [
        "u_gt_226_refclk_sync",
        // The IP's done flags come in its user clocks, not the window's.
        "u_gt_226_done_sync",
        "u_gt_p0_err_sync",
        "u_gt_p0_stat_sync",
        "u_gt_p0_txctl_sync",
        "u_gt_p1_rxctl_sync",
    ] {
        assert!(harness_xdc.contains(sync), "{sync}: {harness_xdc}");
    }

    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(hns.join("regs.json")).unwrap()).unwrap();
    let names: Vec<&str> = map["registers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    for want in [
        "p0_control",
        "p0_status",
        "p0_prbs_err",
        "p0_refclk",
        "p1_control",
    ] {
        assert!(names.contains(&want), "{want}: {names:?}");
    }
}

/// A 100 MHz reference clock cannot make 10GBASE-R; the error offers a rate
/// it can make, and `line_gbps` takes it.
#[test]
fn a_gt_bundle_runs_at_the_rate_its_refclk_makes() {
    let generate = |line: &str| {
        let harness =
            format!("{HARNESS_TOML}\n[bundle.p0]\nbacking = \"gt\"\nlane = \"sfp.0\"\n{line}");
        let dir = fixture(&veryl_toml(), &harness);
        // Test values; not the board's real SFP pins.
        fs::write(
            dir.path().join("gt.toml"),
            "[gt.quad.226]\nrefclk = { index = 0, pin_p = \"P6\", freq_mhz = 100 }\n\n[gt.cage.sfp]\nkind = \"sfp\"\nlanes = [{ quad = 226, channel = \"X0Y10\", rx_p = \"T2\", tx_p = \"U4\" }]\ntx_diffctrl = 12\n",
        )
        .unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
            .args([
                "gen",
                "--target",
                "xilinx/kcu105",
                "--transport",
                "jtag",
                "--target-patch",
                "gt.toml",
            ])
            .current_dir(dir.path())
            .output()
            .unwrap();
        (dir, out)
    };

    let (_dir, out) = generate("");
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot make 10.3125 Gb/s"), "{stderr}");
    assert!(stderr.contains("line_gbps = 10.3"), "{stderr}");

    let (dir, out) = generate("line_gbps = 10.0\n");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hns = dir.path().join("hns");
    let tcl = fs::read_to_string(hns.join("syn/gt.tcl")).unwrap();
    assert!(tcl.contains("CONFIG.TX_LINE_RATE {10}"), "{tcl}");
    assert!(tcl.contains("CONFIG.TX_REFCLK_FREQUENCY {100}"), "{tcl}");
    // The user clock is 10 GHz / 64 = 156.25 MHz: 6.400 ns.
    let xdc = fs::read_to_string(hns.join("syn/harness.xdc")).unwrap();
    let bound = xdc
        .split("u_gt_p0_txctl_sync/")
        .nth(1)
        .and_then(|rest| rest.lines().nth(2))
        .unwrap_or_default();
    assert!(bound.ends_with(" 6.400"), "{bound}\n{xdc}");
}

/// A `gt` bundle on a board without GTs in its description fails, and says
/// what the description needs.
#[test]
fn a_gt_bundle_on_a_target_without_gt_is_rejected() {
    let harness = format!("{HARNESS_TOML}\n[bundle.p0]\nbacking = \"gt\"\nlane = \"sfp.0\"\n");
    let dir = fixture(&veryl_toml(), &harness);
    // The shipped KCU105 without its `[gt]`: a board with GTH, undescribed.
    let target = dir.path().join("board.toml");
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/targets/targets/xilinx/kcu105/default.toml");
    let text = fs::read_to_string(shipped).unwrap();
    let (without, _) = text.split_once("# --- GT").unwrap();
    fs::write(&target, without).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args(["gen", "--transport", "jtag", "--target-file"])
        .arg(&target)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("harness::gt::target_has_no_gt"), "{stderr}");
}

/// A DUT that is a MAC: a register bundle on an MMCM clock, and XGMII in the
/// clocks of a GT. A test moves `o_p0_txd` to another domain or narrows it.
fn pcs_dut(txd_domain: &str, txd_width: u32) -> String {
    format!(
        r#"
module dut_top (
    i_clk        : input  'core clock    ,
    i_rst        : input  'core reset    ,
    i_csr_wdata  : input  'core logic<8> ,
    o_csr_rdata  : output 'core logic<8> ,
    i_tx_clk     : input  'tx   clock    ,
    i_tx_rst     : input  'tx   reset    ,
    i_rx_clk     : input  'rx   clock    ,
    o_p0_txd     : output '{txd_domain} logic<{txd_width}>,
    o_p0_txc     : output 'tx   logic<8> ,
    i_p0_tx_ready: input  'tx   logic    ,
    i_p0_rxd     : input  'rx   logic<64>,
    i_p0_rxc     : input  'rx   logic<8> ,
    i_p0_rx_valid: input  'rx   logic    ,
) {{
    always_ff (i_clk, i_rst) {{
        if_reset {{
            o_csr_rdata = 0;
        }} else {{
            o_csr_rdata = i_csr_wdata;
        }}
    }}
    unsafe (cdc) {{
        always_ff (i_tx_clk, i_tx_rst) {{
            if_reset {{
                o_p0_txd = 0;
                o_p0_txc = 8'hff;
            }} else if i_p0_tx_ready {{
                o_p0_txd = 0;
                o_p0_txc = 8'hff;
            }}
        }}
    }}
}}
"#
    )
}

/// Generates the `pcs_dut` with the given clock lines, on a test GT lane.
fn generate_pcs(dut: &str, clocks: &str) -> (tempfile::TempDir, std::process::Output) {
    let harness = format!(
        "[dut]\nmodule = \"dut_top\"\n\n[clock.i_clk]\nfreq_mhz = 200\n{clocks}\n[bundle.csr]\ncontract = \"fixed_latency\"\nlatency = 1\nbacking = \"reg\"\n\n[bundle.p0]\nbacking = \"gt\"\nlane = \"sfp.0\"\npcs = \"10gbase-r\"\n"
    );
    let dir = fixture(&veryl_toml(), &harness);
    fs::write(dir.path().join("src").join("fixture.veryl"), dut).unwrap();
    // Test values; not the board's real SFP pins.
    fs::write(
        dir.path().join("gt.toml"),
        "[gt.quad.226]\nrefclk = { index = 0, pin_p = \"P6\", freq_mhz = 156.25 }\n\n[gt.cage.sfp]\nkind = \"sfp\"\nlanes = [{ quad = 226, channel = \"X0Y10\", rx_p = \"T2\", tx_p = \"U4\" }]\ntx_diffctrl = 12\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_veryl-harness"))
        .args([
            "gen",
            "--target",
            "xilinx/kcu105",
            "--transport",
            "jtag",
            "--target-patch",
            "gt.toml",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    (dir, out)
}

const PCS_CLOCKS: &str =
    "\n[clock.i_tx_clk]\nfrom = \"p0.tx\"\n\n[clock.i_rx_clk]\nfrom = \"p0.rx\"\n";

/// A `gt` bundle with `pcs`: the DUT's XGMII meets the PCS, its clocks are the
/// GT's, its reset in the transmit clock is released there, and the PCS has
/// its registers and bounded crossings.
#[test]
fn a_pcs_bundle_gives_the_dut_xgmii_in_the_gt_clocks() {
    let (dir, out) = generate_pcs(&pcs_dut("tx", 64), PCS_CLOCKS);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hns = dir.path().join("hns");
    if let Err(why) = common::veryl_check(&hns) {
        panic!("the PCS harness does not check:\n{why}");
    }

    let top = tight(&fs::read_to_string(hns.join("src/top.veryl")).unwrap());
    for want in [
        "i_tx_clk : gt_226_tx_clk ,",
        "i_rx_clk : gt_p0_rx_clk ,",
        "i_tx_rst : drst_gt_tx_p0 ,",
        "o_p0_txd : xg_p0_txd ,",
        "i_p0_rx_valid: xg_p0_rx_valid,",
        "var xg_p0_txd : 'gt_tx_226 logic<64>;",
        "var xg_p0_rxd : 'gt_rx_p0 logic<64>;",
        "inst u_gt_p0_pcs_tx: hns::pcs_tx (",
        // 125 us of 161.13 MHz.
        "BER_CYCLES: 20142,",
    ] {
        assert!(top.contains(want), "{want}\n{top}");
    }
    // In the simulation top the PCS loops back on the window clock.
    let sim = tight(&fs::read_to_string(hns.join("src/sim.veryl")).unwrap());
    assert!(sim.contains("i_data : xg_p0_line ,"), "{sim}");

    let wrap = fs::read_to_string(hns.join("syn/hns_gt_226_wrap.v")).unwrap();
    assert!(
        wrap.contains(".gtwiz_userdata_tx_in ({p0_tx_data})"),
        "{wrap}"
    );

    let harness_xdc = fs::read_to_string(hns.join("syn/harness.xdc")).unwrap();
    for sync in ["u_gt_p0_pcs_sync", "u_gt_tx_p0_rst_sync"] {
        assert!(harness_xdc.contains(sync), "{sync}: {harness_xdc}");
    }

    let map = fs::read_to_string(hns.join("regs.json")).unwrap();
    assert!(map.contains("\"p0_pcs_err\""), "{map}");
    // regs.md describes the PCS bits of `status` and what `pcs_err` counts.
    let md = fs::read_to_string(hns.join("regs.md")).unwrap();
    for want in [
        "5 PCS block lock",
        "6 PCS high error rate",
        "blocks received while locked",
    ] {
        assert!(md.contains(want), "{want}\n{md}");
    }
}

/// What `gen` refuses about a PCS bundle's clocks and ports, and that each
/// message names the fix.
#[test]
fn a_pcs_bundle_is_refused_when_its_clocks_or_ports_do_not_fit() {
    let refused = |dut: String, clocks: &str| {
        let (_dir, out) = generate_pcs(&dut, clocks);
        assert_ne!(out.status.code(), Some(0));
        String::from_utf8_lossy(&out.stderr).to_string()
    };

    // No DUT clock takes the receive clock.
    let stderr = refused(
        pcs_dut("tx", 64),
        "\n[clock.i_tx_clk]\nfrom = \"p0.tx\"\n\n[clock.i_rx_clk]\nfreq_mhz = 100\n",
    );
    assert!(
        stderr.contains("no DUT clock port takes `p0.rx`"),
        "{stderr}"
    );

    // `from` names a bundle without a PCS.
    let stderr = refused(
        pcs_dut("tx", 64),
        "\n[clock.i_tx_clk]\nfrom = \"csr.tx\"\n\n[clock.i_rx_clk]\nfrom = \"p0.rx\"\n",
    );
    assert!(stderr.contains("not a `gt` one"), "{stderr}");
    assert!(stderr.contains("GT bundles with `pcs`: p0"), "{stderr}");

    // A transmit port in the receive clock's domain.
    let stderr = refused(pcs_dut("rx", 64), PCS_CLOCKS);
    assert!(
        stderr.contains("`o_p0_txd` of bundle `p0` is in domain `'rx`"),
        "{stderr}"
    );
    assert!(stderr.contains("`i_tx_clk`"), "{stderr}");

    // XGMII is 64 bits.
    let stderr = refused(pcs_dut("tx", 32), PCS_CLOCKS);
    assert!(stderr.contains("but `txd` needs"), "{stderr}");
    assert!(
        stderr.contains("Declare `o_p0_txd` as `output logic<64>`"),
        "{stderr}"
    );
}
