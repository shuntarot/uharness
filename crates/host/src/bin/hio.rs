//! A CLI that reaches the generated window over JTAG or PCIe.
//!
//! It has no DUT-specific code. Register names and widths all come from
//! `regs.json`.
//!
//! The probe serial is always given at run time. It names one physical probe,
//! so a target description cannot hold it.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use clap_complete::Shell;
use hns_host::{Batch, Bridge, Bus, Ftdi, Mpsse, ProbeConfig, ReadHandle, Reads};
use hns_regs::{Access, RegisterMap};

#[derive(Parser)]
#[command(
    name = "hio",
    version = env!("HNS_VERSION"),
    about = "Poke a veryl-harness window over JTAG or PCIe",
    long_about = None,
    disable_help_flag = true,
    after_help = "See 'hio help <command>' for more on a command, and 'hio help options' for every option."
)]
struct Cli {
    /// The generated regs.json.
    ///
    /// Names, widths and the window size come from it. Without it: ./regs.json if
    /// there is one, else hns/regs.json, else the only hns/*/regs.json.
    ///
    /// Also read from HIO_REGS, so a cargo runner can point at it from
    /// `[env]` in .cargo/config.toml.
    #[arg(long, value_name = "PATH", env = "HIO_REGS")]
    regs: Option<String>,

    /// Board target, e.g. digilent/arty-a7-35.
    ///
    /// Supplies the probe details that cannot be discovered over USB. Without it, the
    /// one recorded in regs.json is used. The start of the name is enough while only
    /// one board starts that way.
    #[arg(long, value_name = "NAME")]
    target: Option<String>,

    /// A target description of your own, instead of a shipped one.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with = "target",
        hide_short_help = true
    )]
    target_file: Option<PathBuf>,

    /// Layer a TOML patch over the target description.
    ///
    /// Repeatable; applied in order.
    #[arg(long, value_name = "PATH", hide_short_help = true)]
    target_patch: Vec<PathBuf>,

    /// USB vendor id of the probe.
    ///
    /// Defaults to FTDI (0x0403).
    #[arg(long, value_name = "ID", value_parser = parse_u32, hide_short_help = true)]
    vid: Option<u32>,

    /// USB product id.
    ///
    /// Without it, the MPSSE-capable FTDI chips are searched and the one device found
    /// is used; if several match, they are listed.
    #[arg(long, value_name = "ID", value_parser = parse_u32, hide_short_help = true)]
    pid: Option<u32>,

    /// USB interface carrying MPSSE.
    ///
    /// On an FT2232H channel A is 0; channel B is the UART.
    #[arg(long, value_name = "N", hide_short_help = true)]
    interface: Option<u8>,

    /// Match the iProduct string.
    ///
    /// Digilent uses a different one per product: an on-board Arty module reports "Digilent
    /// USB Device", a stand-alone HS1/HS2 reports "Digilent Adept USB Device".
    #[arg(long, value_name = "STRING", hide_short_help = true)]
    product: Option<String>,

    /// Match the serial number, or a part of it that only one probe has.
    ///
    /// Required when more than one probe of the same type is plugged in.
    /// `--serial 8107` picks `210319788107` when no other serial contains
    /// `8107`.
    #[arg(long, value_name = "STRING")]
    serial: Option<String>,

    /// Level-shifter enable as data:direction, e.g. 0x0088:0x008b.
    ///
    /// Without it, a Digilent product string selects the known Digilent value; anything
    /// else drives only the four JTAG pins.
    #[arg(long, value_name = "DATA:DIR", value_parser = parse_pair, hide_short_help = true)]
    layout_init: Option<(u16, u16)>,

    /// Ceiling for TCK in Hz.
    ///
    /// The divisor is rounded so the clock never exceeds it. The default is slow;
    /// raise it once the link is known to work.
    #[arg(long, value_name = "HZ", value_parser = parse_rate_u32, hide_short_help = true)]
    tck_hz: Option<u32>,

    /// Ceiling for TCK in MHz.
    ///
    /// Fractions are fine (0.5 is 500 kHz). The same as --tck-hz, in MHz.
    #[arg(long, value_name = "MHZ", conflicts_with = "tck_hz")]
    tck_mhz: Option<f64>,

    /// TCK cycles to wait between one scan's Update and the next Capture.
    ///
    /// Worked out from `window_clock_mhz` and `window_cycles` in regs.json. This
    /// overrides it, for measuring.
    #[arg(long, value_name = "CYCLES", hide = true)]
    update_gap: Option<usize>,

    /// Instruction register length of the TAP.
    ///
    /// 6 on 7-series. Whatever is used is checked against the IR capture pattern.
    #[arg(long, value_name = "BITS", hide_short_help = true)]
    ir_length: Option<u8>,

    /// IR value selecting the USER slot the bridge sits in.
    ///
    /// 0x02 is USER1 on 7-series.
    #[arg(long, value_name = "IR", value_parser = parse_u32, hide_short_help = true)]
    user1_ir: Option<u32>,

    /// Reach the window over `jtag` (default) or `pcie`.
    ///
    /// A PCIe design carries both, and JTAG is the one that still answers when PCIe does
    /// not -- so it stays the default. `pcie` needs root and a regs.json that names the card.
    #[arg(short = 't', long, value_name = "NAME")]
    transport: Option<String>,

    /// Short for `--transport pcie`.
    #[arg(short = 'p', conflicts_with = "transport")]
    pcie: bool,

    /// Reach the window through a server, e.g. localhost:5555.
    ///
    /// The server is `hio serve` on the machine the board is on, or `veryl harness sim
    /// --addr`. Use the same regs.json as the server. `program` sends the bitstream to the
    /// server; the other commands that need the cable or the card's memory (probe, DMA)
    /// run only on the server's machine.
    #[arg(
        long,
        value_name = "HOST:PORT",
        env = "HIO_CONNECT",
        conflicts_with_all = ["transport", "pcie"],
        hide_short_help = true
    )]
    connect: Option<String>,

    /// PCI address of the card: the first column of `lspci`.
    ///
    /// The domain (`0000:`) may be left out. Without this option the ID in regs.json
    /// picks the card; it is only needed when more than one answers to it.
    #[arg(long, value_name = "BDF", hide_short_help = true)]
    bdf: Option<String>,

    /// Do not check the magic and map hash before acting, or after `program`.
    ///
    /// Only useful when the window is known not to answer yet, or to program
    /// a bitstream that is not a harness: `program` then stops after DONE.
    #[arg(long, hide_short_help = true)]
    no_verify: bool,

    // `run` answers --list before parsing; the field is here for the help.
    /// List all commands.
    #[arg(long)]
    #[allow(dead_code)]
    list: bool,

    /// Print help.
    #[arg(short, long, action = clap::ArgAction::HelpShort)]
    help: Option<bool>,

    /// Without a command, `hio` opens a prompt that keeps the link open.
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a file of commands, holding the link open across them.
    ///
    /// One command per line, written exactly as on the command line. `#` starts a
    /// comment. Two extra commands exist only here: `echo <text>` and `sleep <ms>`.
    Run {
        /// The file, or `-` for standard input.
        file: String,
    },

    /// List the board targets that ship with this build.
    Targets,

    /// List the FTDI probes that are plugged in.
    Probe,

    /// Read the FPGA's temperature and supply voltages over JTAG.
    ///
    /// It uses the system monitor's own JTAG instruction (`sysmon_ir` in the
    /// target's [jtag]), so it works with no bitstream loaded, and while any
    /// design runs. Max and min are kept by the monitor since power-up or the last
    /// erase or configuration, which restart it.
    Sysmon,

    /// Read the FPGA's DNA, its unique ID, over JTAG.
    ///
    /// It uses the DNA's own JTAG instruction (`dna_ir` and `dna_bits` in the
    /// target's [jtag]), so it works with no bitstream loaded, and while any
    /// design runs. Bit 0 of the number is the first bit out of TDO.
    Dna,

    /// Read and write memory through the ARM DAP on the JTAG chain.
    ///
    /// A Zynq-7000 has one. It reaches the PS's memory and registers with no
    /// program on the CPUs. `dap` in the target's [jtag] says where it is.
    #[command(subcommand)]
    Dap(DapCmd),

    /// Write a .bit to the device over JTAG, without Vivado.
    Program {
        /// The .bit that Vivado wrote, or a .svf.
        ///
        /// A raw .bin has no header and is refused, because it carries no device name to
        /// check against the board.
        ///
        /// A .svf is replayed as it is, so it also works on a device this build
        /// does not know. `make svf` writes one next to the .bit.
        ///
        /// Left out, the one beside the register map is used: `syn/output/*.bit`
        /// under the directory regs.json was found in. That is where `gen` puts it,
        /// and the map is what says the bitstream is the right one anyway.
        file: Option<PathBuf>,
        /// Program even though the bitstream names a different device.
        ///
        /// Configuration is volatile, so the worst case is a board that does not come up.
        #[arg(long)]
        allow_any_device: bool,
        /// How long to wait for the configuration memory to clear, in milliseconds.
        ///
        /// Clearing takes longer on bigger devices, and waiting too little makes the data
        /// that follows be ignored -- with no error, just a board that stays dark.
        #[arg(long, value_name = "MS", default_value_t = 200)]
        erase_wait_ms: u64,
    },

    /// Clear the configuration memory and stop there.
    ///
    /// On a board that was running, the heartbeat UART stops. Configuration is
    /// volatile, so a power cycle brings the board back.
    Erase,

    /// Check the board is running this register map.
    ///
    /// Reads the magic and the map hash and compares them with regs.json.
    Id,

    /// Read a register, or a range of a region.
    ///
    /// `read <register>` or `read <region> <offset> [words]`. A byte offset like
    /// 0x08 works in place of a register name.
    Read {
        /// Register name, region name, or a byte offset like 0x08.
        who: String,
        /// Byte offset inside the region. Regions only.
        #[arg(value_parser = parse_u64)]
        at: Option<u64>,
        /// How many words to read. Regions only; one by default.
        #[arg(value_parser = parse_usize)]
        words: Option<usize>,
    },

    /// Write a register, or a range of a region.
    ///
    /// `write <register> <word>...` or `write <region> <offset> <word>...`.
    Write {
        /// Register name, region name, or a byte offset like 0x08.
        who: String,
        /// Words to write, lowest first. For a region, the offset comes first.
        ///
        /// Decimal, or 0x-prefixed hex. A register wider than one word takes one value per
        /// word; a single value is also accepted for registers of at most two words.
        #[arg(required = true, value_parser = parse_u64)]
        values: Vec<u64>,
    },

    /// Wait until a register, or a word of a region, holds a value.
    ///
    /// `wait <register> <value>` or `wait <region> <offset> <value>`. With
    /// --mask only the bits set in the mask are compared: `wait status 0 --mask
    /// 0x4` waits until bit 2 is clear. When --timeout runs out, it fails with
    /// the last value read, which also stops a procedure file.
    Wait {
        /// Register name, region name, or a byte offset like 0x08.
        who: String,
        /// The value to wait for. For a region, the offset comes first.
        #[arg(required = true, num_args = 1..=2, value_parser = parse_u64)]
        values: Vec<u64>,
        /// Compare only these bits. All 32 by default.
        #[arg(long, value_parser = parse_u64)]
        mask: Option<u64>,
        /// Give up after this many seconds. Without it, wait until Ctrl-C.
        #[arg(long, value_name = "SECONDS", value_parser = parse_seconds)]
        timeout: Option<std::time::Duration>,
    },

    /// Read every register in the map and print them.
    Dump,

    /// Reset the DUT, or hold it in reset.
    ///
    /// Only the DUT is reset. Memory contents, `reg` registers and the harness keep
    /// their state. With --hold the DUT stays in reset, so memory can be loaded
    /// before it starts: `hio reset --hold`, `hio load ...`, `hio reset --release`.
    Reset {
        /// Leave the DUT in reset.
        #[arg(long, conflicts_with = "release")]
        hold: bool,
        /// Take the DUT out of reset.
        #[arg(long)]
        release: bool,
    },

    /// Check that the board and this machine are ready, and say what to fix.
    ///
    /// Over JTAG: the window and the memory. Over PCIe also the card, its BAR,
    /// the link, and -- for a design with a requester -- bus mastering, the
    /// IOMMU, huge pages and the engine. Nothing is written.
    Check,

    /// Measure how fast the window can be read.
    ///
    /// This measures the transport, not the DUT.
    Bench {
        /// Region to sweep. Without it, `harness_magic` is read over and over.
        bundle: Option<String>,
        /// Reads per batch. Only when no region is named.
        ///
        /// One batch is one USB round trip until it exceeds the device buffer, at
        /// which point it is split.
        #[arg(long, value_name = "N", default_value_t = 1000)]
        reads: usize,
        /// How many batches to run.
        #[arg(long, value_name = "R", default_value_t = 10)]
        repeat: usize,
        /// Write as well as read. **This destroys what is in the region.**
        #[arg(long)]
        both: bool,
        /// Byte offset inside the region.
        #[arg(long, value_name = "BYTES", value_parser = parse_u64)]
        base: Option<u64>,
        /// How many bytes to sweep. The whole region by default.
        #[arg(long, value_name = "BYTES", value_parser = parse_u64)]
        size: Option<u64>,
        /// Read with this many threads. PCIe only, and only reads.
        ///
        /// A read over PCIe stalls the core for the whole round trip while the
        /// link sits idle, so other cores can overlap their own. Writes are
        /// posted and already fast.
        #[arg(long, value_name = "N", default_value_t = 1)]
        threads: usize,
        /// Measure all this design and transport can do. Destroys the memories.
        ///
        /// The window (one read per batch, batched reads), each memory region
        /// (writes and reads, and 4 threads over PCIe), the card's DMA in both
        /// directions at several descriptor sizes, and through `hio serve`
        /// the copies to and from the server's host memory.
        #[arg(long, conflicts_with_all = ["bundle", "both", "base", "size", "threads"])]
        suite: bool,
        /// Also add the suite to FILE as one line of JSON, to keep as a record.
        #[arg(long, value_name = "FILE", requires = "suite")]
        json: Option<PathBuf>,
    },

    /// Load a file into a memory bundle, one entry at a time.
    Load {
        /// Bundle name, as it appears in Harness.toml.
        bundle: String,
        /// The file to load.
        ///
        /// A .elf is placed by its program headers; anything else is taken as raw
        /// bytes and needs --at to say where it goes.
        file: PathBuf,
        /// Entry index to start at, for a raw file.
        #[arg(long, value_name = "N", default_value_t = 0)]
        at: usize,
        /// Address that entry 0 of this memory has in the DUT's address space.
        ///
        /// An ELF segment at address A goes to entry (A - base) / entry-bytes, so this is
        /// what places the program. The default is the bundle's `dut_base` from
        /// regs.json; give it here when the DUT moves addresses itself. Guessing it
        /// wrong puts the program somewhere else, so there is no other default; the
        /// addresses it worked out are printed, to check against the linker script.
        #[arg(long, value_name = "ADDR", value_parser = parse_u64)]
        base: Option<u64>,
        /// Read it back and compare.
        ///
        /// Costs a second pass over the file.
        #[arg(long)]
        verify: bool,
        /// Always go through the window, however much there is.
        ///
        /// For telling the two paths apart while debugging; the output says which
        /// one it used either way.
        #[arg(long, conflicts_with = "dma")]
        pio: bool,
        /// Always have the card move the data, however little there is.
        ///
        /// Refuses rather than falling back, so a machine that cannot do it says
        /// why (`check` reports the same things).
        #[arg(long)]
        dma: bool,
    },

    /// Run firmware on a CPU in the DUT and talk to it.
    #[command(subcommand)]
    Cpu(CpuCmd),

    /// Write a pattern to a memory bundle and read it back.
    ///
    /// This destroys what is in the memory.
    Memtest {
        /// Bundle name, as it appears in Harness.toml.
        bundle: String,
        /// Read back through the window with this many threads. PCIe only.
        ///
        /// Defaults to 4 over PCIe and 1 over JTAG. Over PCIe a read stalls one
        /// core for the whole round trip while the link sits idle, so other cores
        /// can overlap theirs; it stops helping past 4. JTAG walks a single cable.
        /// Asking for threads reads back through the window, since that is the
        /// only path they apply to.
        #[arg(long, value_name = "N")]
        threads: Option<usize>,
        /// Byte offset to start at. Has to land on an entry.
        #[arg(long, value_name = "BYTES", default_value_t = 0, value_parser = parse_u64)]
        base: u64,
        /// How many bytes to test. The whole memory by default.
        #[arg(long, value_name = "BYTES", value_parser = parse_u64)]
        size: Option<u64>,
        /// Vary the pattern. The same seed writes the same values.
        #[arg(long, value_name = "N", default_value_t = 1, value_parser = parse_u32)]
        seed: u32,
        /// Always go through the window, however much there is.
        ///
        /// For telling the two paths apart while debugging; the output says which
        /// one it used either way.
        #[arg(long, conflicts_with = "dma")]
        pio: bool,
        /// Always have the card move the data, however little there is.
        ///
        /// Refuses rather than falling back, so a machine that cannot do it says
        /// why (`check` reports the same things).
        #[arg(long)]
        dma: bool,
    },

    /// Fire one descriptor: the card moves data itself.
    ///
    /// This is the harness's own requester, not the DUT's. By default the card
    /// reads the memory the DUT shares and writes it into a huge page on this
    /// machine; --to-card goes the other way. Either way a pattern is put on
    /// the sending side and poison on the receiving side, so what lands can be
    /// checked against what was meant.
    ///
    /// Fire the first one with the IOMMU still translating (--expect-fault): a
    /// wrong address is refused by the IOMMU and dmesg records the address the
    /// card actually put on the bus, which is what proves the TLP header
    /// without risking memory. Pass the card through only once that matches.
    DmaFire {
        /// Memory bundle to read from. The only one by default.
        bundle: Option<String>,
        /// Byte offset inside that memory.
        #[arg(long, value_name = "BYTES", default_value_t = 0, value_parser = parse_u64)]
        at: u64,
        /// How many bytes to move.
        #[arg(long, value_name = "BYTES", default_value_t = 4, value_parser = parse_u64)]
        len: u64,
        /// Vary the pattern written into the memory first.
        #[arg(long, value_name = "N", default_value_t = 1, value_parser = parse_u32)]
        seed: u32,
        /// Fire with the IOMMU still translating, expecting the access to fault.
        #[arg(long)]
        expect_fault: bool,
        /// Split the payload no larger than this, for measuring.
        ///
        /// The link decides the real limit and the card cannot exceed it; this
        /// only asks for less. 128, 256, 512, 1024, 2048 or 4096.
        #[arg(long, value_name = "BYTES", value_parser = parse_u32)]
        mps: Option<u32>,
        /// Go the other way: the card reads host memory and writes the bundle.
        ///
        /// The pattern is put in the host's page first and the bundle is
        /// poisoned, so what is read back through the window says whether the
        /// completions came home.
        #[arg(long)]
        to_card: bool,
        /// Fire at this bus address instead of a page hio hands out.
        ///
        /// For example another card's BAR, for a peer-to-peer test. hio cannot
        /// read that address, so what lands is not checked; with --to-card the
        /// memory is read back and shown. An address in RAM is refused.
        #[arg(long, value_name = "ADDR", value_parser = parse_u64, conflicts_with = "expect_fault")]
        pcie_addr: Option<u64>,
    },

    /// Empty a host_poll_fifo bundle, oldest entry first.
    Drain {
        /// Bundle name, as it appears in Harness.toml.
        bundle: String,
        /// Stop after this many entries.
        #[arg(long, value_name = "N")]
        max: Option<usize>,
        /// Print the entries as text, one byte each.
        ///
        /// For a stream of characters, such as a serial output. The entries
        /// must be at most 8 bits wide.
        #[arg(long)]
        text: bool,
    },

    /// Start, stop and read a trace ring (`backing = "trace"`).
    #[command(subcommand)]
    Trace(TraceCmd),

    /// Count instructions and mark two counts (`backing = "count"`).
    ///
    /// The count is what the DUT reports each cycle, such as the
    /// instructions it retired.
    #[command(subcommand)]
    Count(CountCmd),

    /// Drive the GTs of `gt` bundles: loopback, PRBS, reset.
    ///
    /// Without bundle names, a command acts on every `gt` bundle.
    #[command(subcommand)]
    Gt(GtCmd),

    /// Hand host memory to a `host_mem` bundle (PCIe).
    ///
    /// It works in a procedure file or at the prompt, which hold the page.
    #[command(subcommand)]
    Hostmem(HostmemCmd),

    /// Serve the window to `hio --connect` on other machines.
    ///
    /// Opens the window as any command does (JTAG, or PCIe with `-p`) and keeps it
    /// open. One client at a time. There is no password: keep the default address
    /// and reach it with `ssh -L`. Ctrl-C stops it.
    Serve {
        /// Where to listen. Port 0 picks a free one.
        #[arg(long, value_name = "IP:PORT", default_value = "127.0.0.1:0")]
        listen: String,
    },

    /// Print a shell completion script on standard output.
    ///
    /// Install it where the shell looks, then start a new shell; the manual has the
    /// paths. Register and bundle names are not completed -- they live in regs.json.
    Completions {
        /// bash, zsh, fish, elvish or powershell.
        shell: Shell,
    },
}

/// `hio dap`: the ARM DAP on the JTAG chain.
#[derive(Subcommand)]
enum DapCmd {
    /// Show the DAP's IDCODE and every access port it has.
    Info,
    /// Read 32-bit words through a memory access port.
    Read {
        /// The address, in the system's address map (not a bundle offset).
        #[arg(value_parser = parse_u32)]
        addr: u32,
        /// How many words.
        #[arg(default_value_t = 1)]
        words: u32,
        #[command(flatten)]
        ap: ApArg,
    },
    /// Write 32-bit words through a memory access port, one after another.
    Write {
        #[arg(value_parser = parse_u32)]
        addr: u32,
        #[arg(value_parser = parse_u32, required = true)]
        values: Vec<u32>,
        #[command(flatten)]
        ap: ApArg,
    },
    /// Set up a Zynq-7000 PS from the `ps7_init.tcl` Vivado wrote.
    ///
    /// Runs its MIO, PLL, clock, DDR and peripheral steps for the silicon
    /// version it finds, then the post-configuration step, which turns on the
    /// level shifters between the PS and the PL. Run it after programming
    /// the PL, once per power-up.
    Ps7Init {
        /// The `ps7_init.tcl` from the PS7 IP's output products.
        file: PathBuf,
        /// Leave out the post-configuration step (level shifters, PL reset).
        #[arg(long)]
        no_post: bool,
        #[command(flatten)]
        ap: ApArg,
    },
}

/// The DAP and the access port the `ps7` steps run through.
struct DapMem<'a, T: hns_host::adi::Tap> {
    dap: &'a mut hns_host::adi::Dap<T>,
    ap: u8,
}

impl<T: hns_host::adi::Tap> hns_host::ps7::Mem for DapMem<'_, T>
where
    T::Error: std::fmt::Debug,
{
    type Error = String;
    fn read32(&mut self, addr: u32) -> Result<u32, String> {
        self.dap.read32(self.ap, addr).map_err(|e| e.to_string())
    }
    fn write32(&mut self, addr: u32, value: u32) -> Result<(), String> {
        self.dap
            .write32(self.ap, addr, value)
            .map_err(|e| e.to_string())
    }
}

#[derive(clap::Args, Debug, Clone)]
struct ApArg {
    /// The access port to use.
    ///
    /// Without it, `mem_ap` in the target's `dap`. `hio dap info` lists them.
    #[arg(long)]
    ap: Option<u8>,
    /// The CSW the access port uses, instead of the one it holds.
    ///
    /// Its protection bits decide what kind of master the access looks like
    /// (privileged, secure, debug). The size is always set to 32 bits.
    #[arg(long, value_parser = parse_u32)]
    csw: Option<u32>,
}

/// `hio trace`: the ring of a `trace` bundle. Each command takes the bundle
/// name, which may be left out when the design has one trace.
#[derive(Subcommand)]
enum TraceCmd {
    /// Empty the ring and record from now on.
    ///
    /// Without a trigger it records until `stop`. With one, it keeps
    /// `--after` records past the trigger and then freezes.
    Start {
        bundle: Option<String>,
        /// Trigger when a field has this value, such as `pc_rdata=0x80001234`.
        ///
        /// `field=value/mask` tests some bits, and `field!=0` that it is not
        /// 0. Repeat it for an AND. Only the ports in `trigger` in
        /// Harness.toml can trigger.
        #[arg(long, value_name = "FIELD=VALUE[/MASK]")]
        when: Vec<String>,
        /// Trigger on the first beat, on no condition.
        #[arg(long, conflicts_with = "when")]
        now: bool,
        /// Records to keep after the trigger, then freeze (default 0).
        #[arg(long, value_name = "N")]
        after: Option<u32>,
    },
    /// Stop recording. The ring keeps the last records.
    Stop { bundle: Option<String> },
    /// Say whether it records, and how many records the ring holds.
    Status { bundle: Option<String> },
    /// Print the records, oldest first.
    ///
    /// Stop the trace first, or halt the CPU: records that arrive while the
    /// ring is read are mixed in, and a warning says so.
    Dump {
        bundle: Option<String>,
        /// Only the newest N records.
        #[arg(long, value_name = "N")]
        last: Option<usize>,
    },
}

/// `hio count`: a `count` bundle.
#[derive(Subcommand)]
enum CountCmd {
    /// Start over and count: both counts and both marks return to 0.
    ///
    /// The first cycle the count reaches `--start`, and the first it reaches
    /// `--end`, are kept with the count then. With `--halt`, the harness
    /// also asks the Debug Module to halt the hart there. The hart stops a
    /// few instructions later; `minstret` says how many.
    Start {
        bundle: Option<String>,
        /// The count to mark first.
        #[arg(long, value_name = "N", value_parser = parse_u64)]
        start: Option<u64>,
        /// The count to mark second.
        #[arg(long, value_name = "N", value_parser = parse_u64)]
        end: Option<u64>,
        /// Halt when this mark is reached. Needs `halt` in the bundle.
        #[arg(long, value_enum)]
        halt: Option<HaltAt>,
        /// The hart to halt, or `all`.
        ///
        /// `all` sets the Debug Module's hart array window first, so the one
        /// write reaches every hart at once.
        #[arg(long, value_name = "N|all", default_value = "0", value_parser = parse_hart)]
        hart: HartChoice,
    },
    /// Stop counting. The counts and the marks stay.
    Stop { bundle: Option<String> },
    /// Print the counts and the marks.
    Status {
        bundle: Option<String>,
        /// Also add them as one record to a file: `.csv` or `.jsonl`.
        ///
        /// A CSV file gets its header when it is new or empty, and a record
        /// whose columns differ from that header is refused. A `.jsonl` file
        /// takes one JSON object per line. A mark not set, or not reached,
        /// leaves its fields empty (`null`).
        #[arg(long, value_name = "FILE")]
        append: Option<PathBuf>,
        /// A field of your own for the record, such as `bench=gcc`.
        ///
        /// Repeat it for more. Tags come first, in the order given.
        #[arg(long, value_name = "NAME=VALUE", requires = "append")]
        tag: Vec<String>,
    },
}

/// `hio gt`: the GTs of `gt` bundles.
#[derive(Subcommand)]
enum GtCmd {
    /// Print each lane's state, its PRBS errors, and its reference clock.
    ///
    /// The reference clock frequency comes from two reads of its count about
    /// half a second apart, timed by this machine. The `±` says how far the
    /// time of each read could be off.
    Status { bundles: Vec<String> },
    /// Loop the lane back inside the GT, or stop.
    ///
    /// `near-pma` returns what the lane sends to its own receiver before the
    /// pins, so nothing outside the FPGA is needed.
    Loopback {
        mode: GtLoopback,
        bundles: Vec<String>,
    },
    /// Send and check a PRBS (7, 9, 15, 23 or 31), or `off`.
    ///
    /// The error count starts again from 0.
    Prbs {
        /// 7, 9, 15, 23, 31, or off.
        #[arg(value_parser = parse_prbs)]
        pattern: u32,
        bundles: Vec<String>,
    },
    /// Hold the transmitter quiet (`on`), or let it send (`off`).
    Inhibit {
        /// on or off.
        #[arg(value_parser = parse_on_off, action = clap::ArgAction::Set)]
        state: bool,
        bundles: Vec<String>,
    },
    /// Set the error counts to 0: the PRBS errors, and the PCS's bad blocks.
    Clear { bundles: Vec<String> },
    /// Reset the GTs, and wait until they are out of reset.
    ///
    /// Every lane of a bundle's quad is reset with it: the GT IP has one
    /// reset per quad.
    Reset { bundles: Vec<String> },
}

/// The GT's `LOOPBACK` modes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
enum GtLoopback {
    Off,
    NearPcs,
    NearPma,
    FarPma,
    FarPcs,
}

impl GtLoopback {
    /// The GT's `LOOPBACK` code.
    fn code(self) -> u32 {
        match self {
            GtLoopback::Off => 0,
            GtLoopback::NearPcs => 1,
            GtLoopback::NearPma => 2,
            GtLoopback::FarPma => 4,
            GtLoopback::FarPcs => 6,
        }
    }

    fn of_code(code: u32) -> String {
        match code {
            0 => "off".into(),
            1 => "near-pcs".into(),
            2 => "near-pma".into(),
            4 => "far-pma".into(),
            6 => "far-pcs".into(),
            other => format!("code {other}"),
        }
    }
}

/// The PRBS patterns of the GT, by the length of their register, and their
/// `TXPRBSSEL` / `RXPRBSSEL` codes.
const GT_PRBS: [(u32, u32); 5] = [(7, 1), (9, 2), (15, 3), (23, 4), (31, 5)];

/// `7` .. `31` or `off`, to the GT's PRBS code.
fn parse_prbs(text: &str) -> Result<u32, String> {
    if text == "off" {
        return Ok(0);
    }
    let length = text.strip_prefix("prbs").unwrap_or(text);
    GT_PRBS
        .iter()
        .find(|(n, _)| length.parse() == Ok(*n))
        .map(|(_, code)| *code)
        .ok_or_else(|| format!("`{text}` is not a PRBS: give 7, 9, 15, 23, 31 or off."))
}

fn parse_on_off(text: &str) -> Result<bool, String> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("`{text}`: give on or off.")),
    }
}

/// `hio gt`.
fn gt(bus: &mut Bus, map: &RegisterMap, cmd: &GtCmd) -> Result<(), String> {
    use hns_regs::gt::*;

    let (GtCmd::Status { bundles }
    | GtCmd::Loopback { bundles, .. }
    | GtCmd::Prbs { bundles, .. }
    | GtCmd::Inhibit { bundles, .. }
    | GtCmd::Clear { bundles }
    | GtCmd::Reset { bundles }) = cmd;
    // Only a `gt` has a `prbs_err` register.
    let all: Vec<&str> = map
        .registers
        .iter()
        .filter(|r| r.role.as_deref() == Some("prbs_err"))
        .filter_map(|r| r.bundle.as_deref())
        .collect();
    if all.is_empty() {
        return Err(
            "this design has no GT: no bundle in Harness.toml has `backing = \"gt\"`.".to_string(),
        );
    }
    let names: Vec<&str> = if bundles.is_empty() {
        all.clone()
    } else {
        let mut names = Vec::new();
        for name in bundles {
            if !all.contains(&name.as_str()) {
                return Err(format!(
                    "`{name}` is not a GT bundle. GT bundles here: {}.",
                    all.join(", ")
                ));
            }
            names.push(name.as_str());
        }
        names
    };
    let reg = |name: &str, role: &str| -> Result<u32, String> {
        role_of(map, name, role)
            .map(|r| r.offset as u32)
            .ok_or_else(|| {
                format!("regs.json has no `{name}_{role}`. Regenerate it with this veryl-harness.")
            })
    };
    let field = |value: u32, (low, width): (u32, u32)| (value >> low) & ((1 << width) - 1);
    let set_field = |value: u32, (low, width): (u32, u32), to: u32| {
        let mask = ((1 << width) - 1) << low;
        (value & !mask) | ((to << low) & mask)
    };
    let bit = |value: u32, at: u32| (value >> at) & 1 == 1;
    let set_bit = |value: u32, at: u32, on: bool| {
        if on {
            value | (1 << at)
        } else {
            value & !(1 << at)
        }
    };

    // Reads every named bundle's control register.
    let controls = |bus: &mut Bus| -> Result<Vec<(u32, u32)>, String> {
        let mut b = Batch::new();
        let mut at = Vec::new();
        for name in &names {
            let offset = reg(name, "control")?;
            at.push((offset, b.read(offset)));
        }
        let got = bus.run(&b)?;
        Ok(at.into_iter().map(|(offset, h)| (offset, got[h])).collect())
    };
    // Writes each control register changed by `change`.
    let update = |bus: &mut Bus,
                  current: &[(u32, u32)],
                  change: &dyn Fn(u32) -> u32|
     -> Result<Vec<(u32, u32)>, String> {
        let mut b = Batch::new();
        let mut next = Vec::new();
        for &(offset, value) in current {
            let value = change(value);
            b.write(offset, value);
            next.push((offset, value));
        }
        bus.run(&b)?;
        Ok(next)
    };
    // Raises a bit, then lowers it: the harness holds while it is 1.
    let pulse = |bus: &mut Bus, current: &[(u32, u32)], at: u32| -> Result<(), String> {
        let raised = update(bus, current, &|v| set_bit(v, at, true))?;
        update(bus, &raised, &|v| set_bit(v, at, false))?;
        Ok(())
    };
    // Resets the GTs of the named bundles (the whole quad of each) and waits
    // until they are out of reset. The IP takes a few milliseconds to bring
    // the PLL and the lanes back.
    let reset = |bus: &mut Bus, current: &[(u32, u32)]| -> Result<(), String> {
        pulse(bus, current, CONTROL_RESET)?;
        let started = std::time::Instant::now();
        let ready = (1 << STATUS_TX_DONE) | (1 << STATUS_RX_DONE);
        loop {
            let mut b = Batch::new();
            let mut handles = Vec::new();
            for name in &names {
                handles.push(b.read(reg(name, "status")?));
            }
            let got = bus.run(&b)?;
            let waiting: Vec<&str> = names
                .iter()
                .zip(&handles)
                .filter(|(_, h)| got[**h] & ready != ready)
                .map(|(name, _)| *name)
                .collect();
            if waiting.is_empty() {
                return Ok(());
            }
            if started.elapsed() > std::time::Duration::from_secs(1) {
                return Err(format!(
                    "{}: still in reset after 1 s. Is the reference clock there? \
                     `hio gt status` shows it.",
                    waiting.join(", ")
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    match cmd {
        GtCmd::Status { .. } => {
            let mut b = Batch::new();
            let mut handles = Vec::new();
            for name in &names {
                // Only a bundle with a PCS has `pcs_err`.
                let pcs = role_of(map, name, "pcs_err").map(|r| b.read(r.offset as u32));
                handles.push((
                    b.read(reg(name, "control")?),
                    b.read(reg(name, "status")?),
                    b.read(reg(name, "prbs_err")?),
                    pcs,
                ));
            }
            let got = bus.run(&b)?;
            let refclk = refclk_mhz(bus, &names, &reg)?;
            for (i, name) in names.iter().enumerate() {
                let (control, status, errors) =
                    (got[handles[i].0], got[handles[i].1], got[handles[i].2]);
                let pcs_errors = handles[i].3.map(|h| got[h]);
                let yes_no = |at: u32, yes: &str, no: &str| {
                    if bit(status, at) {
                        yes.to_string()
                    } else {
                        no.to_string()
                    }
                };
                let prbs = field(control, CONTROL_PRBS);
                println!("{name}");
                if bit(control, CONTROL_RESET) {
                    println!("  held in reset by the host");
                }
                println!(
                    "  tx        {}{}",
                    yes_no(STATUS_TX_DONE, "out of reset", "in reset"),
                    if bit(control, CONTROL_TX_INHIBIT) {
                        ", held quiet"
                    } else {
                        ""
                    }
                );
                println!(
                    "  rx        {}, clock {}",
                    yes_no(STATUS_RX_DONE, "out of reset", "in reset"),
                    yes_no(STATUS_RX_CLOCK, "runs", "stopped")
                );
                println!(
                    "  power     {}",
                    yes_no(STATUS_POWER_GOOD, "good", "not good")
                );
                println!(
                    "  loopback  {}",
                    GtLoopback::of_code(field(control, CONTROL_LOOPBACK))
                );
                match GT_PRBS.iter().find(|(_, code)| *code == prbs) {
                    None if prbs == 0 => println!("  prbs      off"),
                    None => println!("  prbs      code {prbs}"),
                    Some((length, _)) => println!(
                        "  prbs      PRBS-{length}, {}, {errors} error cycles",
                        yes_no(STATUS_PRBS_LOCKED, "locked", "not locked")
                    ),
                }
                if let Some(pcs_errors) = pcs_errors {
                    println!(
                        "  pcs       {}{}, {pcs_errors} bad blocks",
                        yes_no(STATUS_BLOCK_LOCK, "block lock", "no block lock"),
                        if bit(status, STATUS_HI_BER) {
                            ", high error rate"
                        } else {
                            ""
                        }
                    );
                }
                match refclk[i] {
                    (mhz, _) if mhz < 0.001 => println!("  refclk    not running"),
                    (mhz, err) => println!("  refclk    {mhz:.3} MHz (± {err:.3} MHz)"),
                }
            }
            Ok(())
        }
        GtCmd::Loopback { mode, .. } => {
            let current = controls(bus)?;
            let current = update(bus, &current, &|v| {
                set_field(v, CONTROL_LOOPBACK, mode.code())
            })?;
            // The receiver does not always find the new path by itself:
            // measured, a lane lost its PRBS lock until the GT was reset.
            reset(bus, &current)?;
            println!(
                "{}: loopback {}; reset",
                names.join(", "),
                GtLoopback::of_code(mode.code())
            );
            Ok(())
        }
        GtCmd::Prbs { pattern, .. } => {
            let current = controls(bus)?;
            let current = update(bus, &current, &|v| set_field(v, CONTROL_PRBS, *pattern))?;
            // The checker counts errors until it locks onto the pattern.
            std::thread::sleep(std::time::Duration::from_millis(10));
            pulse(bus, &current, CONTROL_PRBS_CLEAR)?;
            let what = GT_PRBS
                .iter()
                .find(|(_, code)| code == pattern)
                .map_or("off".to_string(), |(length, _)| format!("PRBS-{length}"));
            println!("{}: prbs {what}; errors cleared", names.join(", "));
            Ok(())
        }
        GtCmd::Inhibit { state, .. } => {
            let current = controls(bus)?;
            update(bus, &current, &|v| set_bit(v, CONTROL_TX_INHIBIT, *state))?;
            let what = if *state { "held quiet" } else { "sending" };
            println!("{}: tx {what}", names.join(", "));
            Ok(())
        }
        GtCmd::Clear { .. } => {
            let current = controls(bus)?;
            pulse(bus, &current, CONTROL_PRBS_CLEAR)?;
            println!("{}: errors cleared", names.join(", "));
            Ok(())
        }
        GtCmd::Reset { .. } => {
            let current = controls(bus)?;
            reset(bus, &current)?;
            println!("{}: reset; out of reset again", names.join(", "));
            Ok(())
        }
    }
}

/// Each bundle's reference clock in MHz, with how far off it may be.
///
/// Reads every count twice, half a second apart. A read's time is taken
/// halfway through it; the read's own length bounds the error.
fn refclk_mhz(
    bus: &mut Bus,
    names: &[&str],
    reg: &dyn Fn(&str, &str) -> Result<u32, String>,
) -> Result<Vec<(f64, f64)>, String> {
    let mut b = Batch::new();
    let mut handles = Vec::new();
    for name in names {
        handles.push(b.read(reg(name, "refclk")?));
    }
    let origin = std::time::Instant::now();
    let sample = |bus: &mut Bus| -> Result<(Vec<u32>, f64, f64), String> {
        let before = std::time::Instant::now();
        let got = bus.run(&b)?;
        let took = before.elapsed().as_secs_f64();
        let at = before.duration_since(origin).as_secs_f64() + took / 2.0;
        Ok((handles.iter().map(|h| got[*h]).collect(), at, took))
    };
    let (first, t0, d0) = sample(bus)?;
    std::thread::sleep(std::time::Duration::from_millis(500));
    let (second, t1, d1) = sample(bus)?;
    let gate = t1 - t0;
    Ok(first
        .iter()
        .zip(&second)
        .map(|(a, b)| {
            let mhz = f64::from(b.wrapping_sub(*a)) / gate / 1e6;
            (mhz, mhz * (d0 + d1) / 2.0 / gate)
        })
        .collect())
}

/// The harts a `count` halts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HartChoice {
    One(u32),
    All,
}

fn parse_hart(s: &str) -> Result<HartChoice, String> {
    if s == "all" {
        return Ok(HartChoice::All);
    }
    parse_u64(s)
        .ok()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n < 1 << 20)
        .map(HartChoice::One)
        .ok_or_else(|| format!("`{s}` is not a hart: give a number or `all`"))
}

/// Which mark of a `count` halts the hart.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum HaltAt {
    Start,
    End,
    Both,
}

/// `hio hostmem`: the host memory a `host_mem` bundle reaches.
///
/// The page is held only while a procedure file (`hio run`) or the prompt
/// runs, so these work there and not as one command.
#[derive(Subcommand)]
enum HostmemCmd {
    /// Get one huge page and hand it to the bundle.
    ///
    /// Writes its bus address to `<bundle>_base` and switches `<bundle>_on`
    /// on. The page starts as zeros. When the procedure or the prompt ends,
    /// the bundle is switched off before the page is freed.
    Attach { bundle: String },
    /// Switch the bundle off and free its page.
    Detach { bundle: String },
    /// Copy a file into the page.
    Load {
        bundle: String,
        file: PathBuf,
        /// Byte offset in the page: the DUT address where the file starts.
        #[arg(long, value_name = "BYTES", default_value_t = 0, value_parser = parse_u64)]
        at: u64,
    },
    /// Print 32-bit words of the page.
    Read {
        bundle: String,
        /// Byte offset in the page.
        #[arg(value_parser = parse_u64)]
        at: u64,
        /// How many words (default 1).
        words: Option<usize>,
    },
    /// Write 32-bit words into the page.
    Write {
        bundle: String,
        /// Byte offset in the page.
        #[arg(value_parser = parse_u64)]
        at: u64,
        /// Words to write, lowest first. Decimal, or 0x-prefixed hex.
        #[arg(required = true, value_parser = parse_u64)]
        values: Vec<u64>,
    },
    /// Write bytes of the page to a file.
    Save {
        bundle: String,
        file: PathBuf,
        /// Byte offset in the page.
        #[arg(long, value_name = "BYTES", default_value_t = 0, value_parser = parse_u64)]
        at: u64,
        /// How many bytes.
        #[arg(long, value_name = "BYTES", value_parser = parse_u64)]
        len: u64,
    },
}

/// `hio cpu`: what needs a CPU in the DUT and an ELF for it.
#[derive(Subcommand)]
enum CpuCmd {
    /// Load an ELF, run it, and connect to its RTT console.
    ///
    /// Made to be a cargo runner (`runner = "hio cpu boot"`). It holds the DUT in
    /// reset, places each segment in every memory that covers its address
    /// (`dut_base` in regs.json), clears the RTT control block, and releases
    /// the DUT. With `_SEGGER_RTT` it then shows up channel 0 and sends keys to
    /// down channel 0; Ctrl-A x leaves. The exit status is the program's, from
    /// `tohost` or from an up channel named `hio-exit`.
    ///
    /// Ctrl-A c switches to the prompt and back. It opens at the CPU
    /// commands (`halt`, `step 3`, `regs`); `hio` reaches the others. The
    /// target's output waits until you go back.
    Boot {
        /// The ELF to run.
        elf: PathBuf,
        /// Stop at the first instruction, at the prompt, before the program
        /// runs.
        ///
        /// Set breakpoints there, then `resume`. It needs the Debug Module on
        /// a reset of its own (`reset` in the `dmi` bundle), so that it is up
        /// while the DUT is held in reset.
        #[arg(long)]
        halt: bool,
        /// Stop on a fault the program did not mean to raise.
        ///
        /// Like `cpu catch`, set at the first instruction: the triggers live
        /// in the core and a reset clears them. Needs what `--halt` needs.
        #[arg(long)]
        catch: bool,
        /// Read what was loaded back and compare it, before the program runs.
        ///
        /// Costs a second pass over the ELF.
        #[arg(long)]
        verify: bool,
        /// Fill every memory the ELF goes to with zeros first.
        ///
        /// DRAM holds noise after power-up. Zeroed, the pages the program
        /// never writes stay zero, and `cpu save` leaves them out.
        #[arg(long)]
        zero: bool,
        #[command(flatten)]
        attach: AttachArgs,
        /// Arguments after the ELF, which are ignored.
        ///
        /// cargo passes the program's arguments here; the firmware has no way
        /// to receive them.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        args: Vec<String>,
    },

    /// Connect to the RTT console of a program that is already running.
    ///
    /// Like `cpu boot`, but it loads nothing and does not touch the reset.
    Console {
        /// The ELF the program was built from. Only its symbols are used.
        elf: PathBuf,
        #[command(flatten)]
        attach: AttachArgs,
    },

    /// Wait until the hart halts or the running program exits.
    ///
    /// For a script that resumes a hart (`cpu restore --resume`) and waits
    /// for the end. The exit status is 0 on a halt, the program's own on an
    /// exit (`tohost` or the up channel `hio-exit`), and 124 when `--timeout`
    /// runs out. The program's RTT output is printed; keys are not read.
    /// Without the ELF only a halt is waited for. A hart halted already
    /// counts as halted.
    Wait {
        /// The ELF the program was built from, to find `tohost` and RTT.
        elf: Option<PathBuf>,
        #[command(flatten)]
        attach: AttachArgs,
    },

    /// Describe the Debug Module and the hart.
    ///
    /// Reads the Debug Module's own registers and leaves the hart as it is.
    /// A halted hart also shows its ISA and its triggers.
    Info {
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Read a DMI register, or write one.
    ///
    /// The register is a name (`dmstatus`) or a number (`0x11`). This goes
    /// past the debugger: a read or a write can change what the Debug Module
    /// does next.
    Dmi {
        /// Register name or number.
        reg: String,
        /// The value to write. Without it, the register is read.
        #[arg(value_parser = parse_u32)]
        value: Option<u32>,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Halt the hart and show where it stopped.
    Halt {
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Let a halted hart run.
    Resume {
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Measure the IPC of the program that runs on the hart.
    ///
    /// It halts the hart, reads `mcycle` and `minstret`, lets it run for the
    /// given time, halts it and reads them again, then leaves the hart as it
    /// was. The counters are never written; if `mcountinhibit` stops them, it
    /// is lifted for the run and put back.
    Ipc {
        /// How long to let it run, in seconds.
        #[arg(long, value_name = "SECONDS", default_value_t = 1.0)]
        time: f64,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Run one instruction, or `count`, and show the PC after each.
    Step {
        /// How many instructions.
        #[arg(default_value_t = 1)]
        count: u32,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Show the registers of a halted hart, or read or write one.
    ///
    /// A name is `pc`, a GPR (`a0`, `x10`) or a CSR (`mstatus`, `0x300`).
    Regs {
        /// One register.
        name: Option<String>,
        /// The value to write to it.
        #[arg(value_parser = parse_u64)]
        value: Option<u64>,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Read memory at a DUT address, or write it.
    ///
    /// The place is an address or a symbol (with the ELF). It goes through
    /// the window to the memories `dut_base` places there, not through the
    /// CPU, so the hart need not halt; a CPU with a data cache may hold newer
    /// data. `--sba` goes through the Debug Module's System Bus Access
    /// instead. Without a count a symbol is read whole, an address as one
    /// word.
    Mem {
        /// Address or symbol.
        place: String,
        /// How many 32-bit words.
        words: Option<u32>,
        /// Words to write there instead, in order.
        #[arg(long, num_args = 1.., value_name = "WORD", value_parser = parse_u32)]
        write: Vec<u32>,
        /// Go through the Debug Module's system bus, not the window.
        ///
        /// Slower, but on a system that keeps its caches coherent with that
        /// bus it sees what the harts see.
        #[arg(long)]
        sba: bool,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Show the instructions at a place, or around the halted pc.
    ///
    /// The place is an address or a symbol (with the ELF). Without one, the
    /// code around the pc is shown, and the pc's line is marked `=>`. The
    /// instructions are read through the window from the memory the DUT
    /// fetches from, so the hart need not halt. A line notes where the ELF
    /// holds other bytes.
    Disasm {
        /// Address or symbol.
        place: Option<String>,
        /// How many instructions. Default: a whole symbol (up to 64), else 12.
        count: Option<u32>,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Set a hardware breakpoint, list them, or clear them.
    ///
    /// The place is an address or a symbol (with the ELF). Without one, the
    /// breakpoints are listed; with `--clear` and no place, all go. A running
    /// hart is halted for a moment to reach the triggers.
    Break {
        /// Address or symbol.
        place: Option<String>,
        /// Clear the breakpoint at the place, or all of them.
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Stop when the program raises a fault, or stop doing so.
    ///
    /// The faults are access faults, misaligned accesses, illegal
    /// instructions and page faults; not `ecall` or `ebreak`, which programs
    /// raise on purpose. The hart stops at the trap handler, and the prompt
    /// says where the fault was. A reset clears it.
    Catch {
        /// Stop catching.
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        hart: HartArgs,
    },

    /// Save the state of the CPU to a directory: registers, memory, devices.
    ///
    /// Every hart is halted and stays halted unless `--resume`. The registers
    /// and the device registers of `checkpoint.mmio` go to `checkpoint.json`,
    /// the harness memories to `memory.elf` (pages of zeros left out), and
    /// each `checkpoint.region` to `<name>.bin`. A core with a write-back
    /// cache needs `checkpoint.flush` in its `dmi` bundle, or memory is read
    /// before the cache has written it.
    Save {
        /// The directory to write. It must not exist yet, or be empty.
        dir: PathBuf,
        /// Save only this memory, or part: `<bundle>[:<offset>:<size>]`.
        ///
        /// The offset is into the memory. Repeat it for several. Default:
        /// every memory, whole. Over JTAG a whole DRAM takes long; name the
        /// part the program uses.
        #[arg(long, value_name = "RANGE")]
        range: Vec<String>,
        /// Read memory through the Debug Module's system bus instead.
        ///
        /// Slow, but a core that keeps the system bus coherent with its
        /// caches gives what the program last wrote, flush or not.
        #[arg(long)]
        sba: bool,
        /// Let the harts run again afterwards.
        #[arg(long)]
        resume: bool,
        /// The `dmi` bundle, when the design has more than one.
        #[arg(long, value_name = "BUNDLE")]
        dmi: Option<String>,
    },

    /// Put back a state that `cpu save` wrote.
    ///
    /// Every hart is halted; the cache is flushed (`checkpoint.flush`); the
    /// memories, the regions, the device registers and the registers are
    /// written; the harts stay halted unless `--resume`. The checkpoint must
    /// come from the same harness (the map hash).
    Restore {
        /// The directory `cpu save` wrote.
        dir: PathBuf,
        /// Let the harts run afterwards.
        #[arg(long)]
        resume: bool,
        /// The `dmi` bundle, when the design has more than one.
        #[arg(long, value_name = "BUNDLE")]
        dmi: Option<String>,
    },

    /// Reset the hart through the Debug Module (`ndmreset`).
    ///
    /// The Debug Module stays up, and so do the harness memories. What else
    /// `ndmreset` resets is up to the design.
    Reset {
        /// Stop before the first instruction.
        #[arg(long)]
        halt: bool,
        #[command(flatten)]
        hart: HartArgs,
    },
}

/// Which Debug Module and which hart a `cpu` debug command means.
#[derive(clap::Args, Debug, Clone)]
struct HartArgs {
    /// The hart to select.
    #[arg(long, value_name = "N", default_value_t = 0)]
    hart: u32,
    /// The `dmi` bundle, when the design has more than one.
    #[arg(long, value_name = "BUNDLE")]
    dmi: Option<String>,
    /// The program's ELF, for symbols.
    ///
    /// Places can then be named, and PCs are shown inside functions. In the
    /// console the program's own ELF is used.
    #[arg(long, value_name = "PATH")]
    elf: Option<PathBuf>,
}

/// How `cpu boot` and `cpu console` find the RTT control block.
#[derive(clap::Args, Debug, Clone)]
struct AttachArgs {
    /// Address of the RTT control block, instead of `_SEGGER_RTT`.
    ///
    /// For an image whose symbols are not physical addresses, such as a kernel
    /// behind an MMU.
    #[arg(long, value_name = "ADDR", value_parser = parse_u64)]
    rtt: Option<u64>,
    /// The field widths of the control block, when they cannot be told apart.
    ///
    /// `rtt-target` makes every field as wide as a pointer; SEGGER's C code
    /// keeps the numbers at 32 bits.
    #[arg(long, value_name = "LAYOUT")]
    rtt_layout: Option<RttLayout>,
    /// How long to wait for the program to set up RTT, in milliseconds.
    #[arg(long, value_name = "MS", default_value_t = 3000)]
    wait_ms: u64,
    /// Give up when the program has not exited after this many seconds.
    ///
    /// The exit status is then 124, as from `timeout(1)`. Without it, `hio`
    /// waits until Ctrl-A x, which a test run cannot press.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds)]
    timeout: Option<std::time::Duration>,
}

/// The exit status when `--timeout` runs out.
const TIMED_OUT: i32 = 124;

fn parse_seconds(s: &str) -> Result<std::time::Duration, String> {
    let secs: f64 = s
        .trim()
        .parse()
        .map_err(|_| format!("`{s}` is not a number of seconds"))?;
    std::time::Duration::try_from_secs_f64(secs)
        .map_err(|_| format!("`{s}` is not a time hio can wait (it must be 0 or more)"))
}

#[derive(clap::ValueEnum, Debug, Clone, Copy)]
enum RttLayout {
    RttTarget,
    Segger,
}

fn parse_u32(s: &str) -> Result<u32, String> {
    let v = parse_u64(s)?;
    u32::try_from(v).map_err(|_| format!("{s:?} does not fit in 32 bits"))
}

fn parse_u16(s: &str) -> Result<u16, String> {
    let v = parse_u64(s)?;
    u16::try_from(v).map_err(|_| format!("{s:?} does not fit in 16 bits"))
}

fn parse_u64(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(&h.replace('_', ""), 16)
            .map_err(|e| format!("{s:?} is not a number ({e})"));
    }
    // Accept `4k` and `256M`, the same spellings as `Harness.toml`. The rule
    // lives only in `hns-regs`, `_` handling included. Stripping `_` here would
    // make the error quote a spelling the user did not type.
    hns_regs::parse_size(s)
}

fn parse_usize(s: &str) -> Result<usize, String> {
    let v = parse_u64(s)?;
    usize::try_from(v).map_err(|_| format!("{v} does not fit on this machine"))
}

/// Parses a rate. Unlike a size, the suffixes are powers of 1000: `15M` Hz is
/// 15,000,000.
fn parse_rate_u32(s: &str) -> Result<u32, String> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u32::from_str_radix(&h.replace('_', ""), 16)
            .map_err(|e| format!("{s:?} is not a number ({e})"));
    }
    let v = hns_regs::parse_rate(s)?;
    u32::try_from(v).map_err(|_| format!("{v} does not fit in 32 bits"))
}

fn parse_pair(s: &str) -> Result<(u16, u16), String> {
    let (a, b) = s
        .split_once(':')
        .ok_or_else(|| format!("expected `data:direction`, got {s:?}"))?;
    Ok((parse_u16(a)?, parse_u16(b)?))
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// Builds a `ProbeConfig` from what is plugged in.
///
/// It does not guess. A value it cannot fill stops it with a message that says
/// what to pass. Filled values are checked later (IR capture pattern, magic).
fn resolve_probe(cli: &Cli) -> Result<ProbeConfig, String> {
    let query = hns_host::probe::Query {
        vid: cli.vid.map(|v| v as u16),
        pid: cli.pid.map(|v| v as u16),
        product: cli.product.clone(),
        serial: cli.serial.clone(),
        interface: cli.interface,
        layout_init: cli.layout_init,
        tck_hz: cli
            .tck_hz
            .or_else(|| cli.tck_mhz.map(|mhz| (mhz * 1e6) as u32)),
        ir_length: cli.ir_length,
        user1_ir: cli.user1_ir,
    };
    Ok(hns_host::probe::resolve(&query, &load_target(cli)?)?)
}

/// Upper bound on what `bench` sweeps without `--size`. It measures time per
/// access, so a few thousand words are enough.
const BENCH_DEFAULT_BYTES: u64 = 16 * 1024;

/// Most entries packed into one batch.
///
/// This is separate from the window size. A large window means fewer base
/// rewrites, but one window per round trip would be millions of frames over
/// JTAG. A lost frame is resent per batch, so a large batch is also costly
/// to resend.
const MAX_BATCH_ENTRIES: usize = 1024;

/// Default thread count for reading a region back over PCIe.
///
/// Measured on VCU118: 1.30us per read with 1 thread, 0.84us with 2, 0.77us
/// with 4, and still 0.77us with 8 or more. A 0.77us serial part cannot
/// overlap, so more threads only wait longer.
const MEMTEST_THREADS: usize = 4;

/// Read back more than this, and the card moves the data. `memtest` also uses
/// it to choose how to write, because the read back costs more.
///
/// The setup cost sets the limit. With 4 threads the window gives 4.8 MB/s
/// and the card 460 MB/s, but taking a huge page and telling the window
/// about it costs about 10ms. They break even near 50KB, so the limit is a
/// little above that.
const DMA_ABOVE: u64 = 64 * 1024;

/// Write only, and more than this, and the card moves the data.
///
/// Window writes are faster than reads: they are posted and do not wait for
/// a round trip (2GB in 75 s, 28.6 MB/s). They break even with the 10ms setup
/// near 290KB.
const DMA_WRITE_ABOVE: u64 = 256 * 1024;

/// Above this size, `memtest` no longer defaults to the whole memory.
const ASK_SIZE_ABOVE: u64 = 1 << 20;

/// Most addresses `memtest` lists. Beyond this it only gives the count.
const SHOW_BAD: usize = 32;

/// Entry count above which `memtest` prints progress.
const PROGRESS_ABOVE: usize = 1 << 16;

/// The `[jtag]` table of the target description. Empty (all `None`) when no
/// target is given.
fn load_target(cli: &Cli) -> Result<hns_targets::Jtag, String> {
    Ok(resolve_target(cli)?
        .as_ref()
        .map(hns_targets::jtag)
        .unwrap_or_default())
}

/// Parses one script line the same way as the command line.
#[derive(Parser)]
#[command(name = "", no_binary_name = true)]
struct Line {
    #[command(subcommand)]
    cmd: Cmd,
}

/// Runs a script file, opening the link once.
///
/// The goal is a procedure that fits in one file. Shell functions carry paths,
/// `--target` and the serial, which differ per person and machine, so a pasted
/// procedure does not reproduce.
///
/// Programming is not allowed in a script, so a script can never erase the
/// board by surprise.
fn run_script(cli: &Cli, file: &str) -> Result<(), String> {
    let text = if file == "-" {
        use std::io::Read;
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("cannot read standard input: {e}"))?;
        s
    } else {
        std::fs::read_to_string(file).map_err(|e| format!("cannot read {file}: {e}"))?
    };

    // Parse the whole file before touching the board. A typo on line 20 must
    // not fail after lines 1-19 have already run.
    let steps = parse_script(&text)?;

    let (map_path, map) = find_regs(cli)?;
    let mut bus = open_bus(cli, &map_path, &map)?;

    if !cli.no_verify {
        bus.check_identity(&map)?;
    }

    let mut pages = HostPages::default();
    let mut ran = Ok(());
    for (n, line, step) in steps {
        ran = run_step(cli, &mut bus, &map, step, Some(&mut pages))
            .map_err(|e| format!("line {n}: {line}\n{e}"));
        if ran.is_err() {
            break;
        }
    }
    // Even after a failed line: a page must never be freed while the DUT can
    // still reach it.
    let closed = pages.close(&mut bus, &map);
    ran.and(closed)
}

/// One line of a script.
enum Step {
    Echo(String),
    Sleep(u64),
    Window(Cmd),
}

/// Parses the whole script into steps. It does not touch the board.
fn parse_script(text: &str) -> Result<Vec<(usize, String, Step)>, String> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let step = parse_step(line).map_err(|e| format!("line {n}: {line}\n{e}"))?;
        out.push((n, line.to_string(), step));
    }
    if out.is_empty() {
        return Err("the script has nothing to run".to_string());
    }
    Ok(out)
}

fn parse_step(line: &str) -> Result<Step, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    match words[0] {
        // Headings and waits, so the output can be pasted as it is.
        "echo" => return Ok(Step::Echo(words[1..].join(" "))),
        "sleep" => {
            let ms: u64 = words
                .get(1)
                .and_then(|w| w.parse().ok())
                .ok_or("sleep needs a number of milliseconds")?;
            return Ok(Step::Sleep(ms));
        }
        _ => {}
    }

    let parsed = Line::try_parse_from(&words).map_err(|e| {
        format!(
            "{}\nCommands are written as on the command line. `echo` and `sleep` also work.",
            e.to_string().trim_end()
        )
    })?;

    match parsed.cmd {
        // Refuse programming and commands that reopen the link. A script that
        // can silently erase the board cannot be trusted.
        Cmd::Program { .. } | Cmd::Erase => Err(
            "programming is not available in a procedure file. Run `hio program` on its own."
                .to_string(),
        ),
        Cmd::Run { .. } => Err("a script cannot run another script".to_string()),
        // They take over the terminal and end the process with the
        // program's status.
        Cmd::Cpu(CpuCmd::Boot { .. } | CpuCmd::Console { .. } | CpuCmd::Wait { .. }) => Err(
            "`cpu boot`, `cpu console` and `cpu wait` end the process with the program's status; \
             run them on their own."
                .to_string(),
        ),
        Cmd::Probe
        | Cmd::Sysmon
        | Cmd::Dna
        | Cmd::Dap(_)
        | Cmd::Targets
        | Cmd::Check
        | Cmd::Serve { .. }
        | Cmd::Completions { .. } => {
            Err("that only makes sense before the link is open; run it on its own.".to_string())
        }
        cmd => Ok(Step::Window(cmd)),
    }
}

fn run_step(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    step: Step,
    pages: Option<&mut HostPages>,
) -> Result<(), String> {
    let cmd = match step {
        Step::Echo(text) => {
            println!("{text}");
            return Ok(());
        }
        Step::Sleep(ms) => {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            return Ok(());
        }
        Step::Window(cmd) => cmd,
    };

    match cmd {
        Cmd::Program { .. }
        | Cmd::Erase
        | Cmd::Run { .. }
        | Cmd::Cpu(CpuCmd::Boot { .. } | CpuCmd::Console { .. } | CpuCmd::Wait { .. })
        | Cmd::Probe
        | Cmd::Sysmon
        | Cmd::Dna
        | Cmd::Dap(_)
        | Cmd::Targets
        | Cmd::Serve { .. }
        | Cmd::Completions { .. } => {
            unreachable!("refused when the script was read")
        }
        Cmd::Cpu(ref cmd @ (CpuCmd::Save { .. } | CpuCmd::Restore { .. })) => {
            checkpoint(cli, bus, map, cmd)
        }
        Cmd::Cpu(cmd) => cpu_debug(bus, map, &cmd, None),
        Cmd::Id => id(bus, map),
        Cmd::Read { who, at, words } => do_read(bus, map, &who, at, words),
        Cmd::Write { who, values } => do_write(bus, map, &who, &values),
        Cmd::Wait {
            who,
            values,
            mask,
            timeout,
        } => do_wait(bus, map, &who, &values, mask, timeout),
        Cmd::Dump => dump(bus, map),
        Cmd::Reset { hold, release } => reset(bus, map, hold, release),
        Cmd::Check => unreachable!("refused by parse_step"),
        Cmd::Drain { bundle, max, text } => drain(bus, map, &bundle, max, text),
        Cmd::Trace(cmd) => trace(bus, map, &cmd),
        Cmd::Count(cmd) => count(bus, map, &cmd),
        Cmd::Gt(cmd) => gt(bus, map, &cmd),
        Cmd::Hostmem(cmd) => match pages {
            Some(pages) => hostmem(cli, bus, map, pages, &cmd),
            None => Err(
                "`hostmem` works at the top prompt and in a procedure file, not here.".to_string(),
            ),
        },
        Cmd::Bench {
            suite: true,
            ref json,
            ..
        } => bench_suite(bus, map, cli, json.as_deref()),
        Cmd::Bench {
            reads,
            repeat,
            bundle,
            both,
            base,
            size,
            threads,
            ..
        } => bench(
            bus,
            map,
            bundle.as_deref(),
            reads,
            repeat,
            both,
            base,
            size,
            threads,
        ),
        Cmd::Memtest {
            ref bundle,
            base,
            size,
            seed,
            threads,
            pio,
            dma,
        } => memtest(bus, map, cli, bundle, base, size, seed, threads, pio, dma),
        Cmd::Load {
            ref bundle,
            ref file,
            at,
            base,
            verify,
            pio,
            dma,
        } => load(bus, map, cli, bundle, file, at, base, verify, pio, dma),
        Cmd::DmaFire {
            bundle,
            at,
            len,
            seed,
            expect_fault,
            mps,
            to_card,
            pcie_addr,
        } => dma_fire(
            bus,
            map,
            cli,
            bundle.as_deref(),
            DmaFireArgs {
                at,
                len,
                seed,
                expect_fault,
                mps,
                to_card,
                pcie_addr,
            },
        ),
    }
}

/// Lists the shipped targets.
///
/// The table shares its layout with `veryl harness targets`
/// (`hns_targets::listing`). It adds what the host can do with each target:
/// reach the window, or program. A gap here should show before anyone tries
/// the board.
fn targets() -> Result<(), String> {
    let entries: Result<Vec<_>, _> = hns_targets::list().into_iter().collect();
    let listed = entries.map_err(|e| format!("{:?}", miette::Report::new(e)))?;
    if listed.is_empty() {
        println!("no target descriptions ship with this build");
        return Ok(());
    }

    let width = hns_targets::name_width(&listed);
    for entry in &listed {
        print!("{}", hns_targets::listing_row(entry, width));
        // A `Listed` entry has no tables, so resolve it again.
        let Ok(t) = hns_targets::resolve(&entry.name, &[]) else {
            continue;
        };
        let j = hns_targets::jtag(&t);
        let mut can = Vec::new();
        if j.user1_ir.is_some() && j.ir_length.is_some() {
            can.push("window");
        }
        if j.jprogram_ir.is_some()
            && j.jstart_ir.is_some()
            && j.bypass_ir.is_some()
            && (j.cfg_in_ir.is_some() || !j.slr_cfg_in_ir.is_empty())
        {
            can.push("program");
        }
        let tck = match (j.host_tck_mhz, j.max_tck_mhz) {
            (Some(h), _) => format!("{h} MHz measured"),
            (None, Some(m)) => format!("{m} MHz is the ceiling, none measured"),
            (None, None) => "no TCK stated".to_string(),
        };
        println!(
            "    jtag: {}  ({tck})",
            if can.is_empty() {
                "nothing yet -- the [jtag] section is not filled in".to_string()
            } else {
                can.join(", ")
            }
        );
    }
    println!();
    println!(
        "`window` means the [jtag] section can reach the harness. `program` means it can\n\
         also write a bitstream."
    );
    Ok(())
}

/// Shows what is plugged in and what answers.
fn probe(cli: &Cli) -> Result<(), String> {
    let found = hns_host::ftdi::candidates(cli.vid.map(|v| v as u16), cli.pid.map(|v| v as u16))
        .map_err(|e| e.to_string())?;
    if found.is_empty() {
        println!("no FTDI probe with an MPSSE channel is plugged in");
        return Ok(());
    }
    for f in &found {
        println!("{f}");
    }
    println!();

    let cfg = resolve_probe(cli)?;
    println!(
        "using   {:04x}:{:04x} interface {}",
        cfg.vid, cfg.pid, cfg.interface
    );
    println!(
        "layout  {:#06x}:{:#06x}",
        cfg.layout_init.0, cfg.layout_init.1
    );
    // The real TCK differs from the one asked for. The divisor is an integer
    // and rounds down (4MHz asked gives 3.75MHz). Print the real value, or a
    // frequency limit is misread while debugging.
    let div = hns_host::mpsse::tck_divisor(cfg.max_tck_hz);
    let real = hns_host::mpsse::tck_hz(div);
    println!(
        "tck     {:.3} MHz (asked for at most {:.3})",
        real as f64 / 1e6,
        cfg.max_tck_hz as f64 / 1e6
    );
    // Also show whether TCK is too fast for the window clock.
    if let Ok(Some((_, map))) = find_regs_opt(cli)
        && let (Some(mhz), Some(cycles)) = (map.window_clock_mhz, map.window_cycles)
    {
        let gap = cli
            .update_gap
            .unwrap_or_else(|| hns_host::mpsse::update_gap(real, mhz, cycles));
        println!("gap     {gap} TCK between scans (window {mhz} MHz, {cycles} cycles per command)");
    }

    let mut m = Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
        .map_err(|e| e.to_string())?;

    // This works without knowing the IR length. If nothing comes back, the
    // signal does not get through at all (often the level shifters).
    let chain = m.scan_chain(8).map_err(|e| e.to_string())?;
    if chain.is_empty() {
        return Err("the TAP answered all ones, which is not an IDCODE.\n\
             TDO never came back. On a Digilent module, the level shifters are off: pass \
             --layout-init. The values are in OpenOCD's interface/ftdi/*.cfg, and they \
             differ between Digilent modules."
            .to_string());
    }
    // The device nearest TDO answers first.
    let ours = cfg.chain.dr.tdo;
    for (i, d) in chain.iter().enumerate() {
        let near = if i == 0 && chain.len() > 1 {
            "  (nearest TDO)"
        } else {
            ""
        };
        let fpga = if i == ours && chain.len() > 1 {
            "  <- the FPGA hio talks to"
        } else {
            ""
        };
        match d {
            hns_host::mpsse::Device::Id(id) => {
                println!("device  {i}: idcode {id:#010x}{near}{fpga}")
            }
            hns_host::mpsse::Device::Bypass => {
                println!("device  {i}: no idcode (bypass){near}{fpga}")
            }
        }
    }
    let expected = cfg.chain.dr.tdo + cfg.chain.dr.tdi + 1;
    if chain.len() != expected {
        // Scans padded for the wrong chain silently reach the wrong device.
        if cfg.chain.is_alone() {
            println!(
                "        note: {} devices are in the chain, and the target says the FPGA is \
                 alone. List the IR lengths of the other devices in its [jtag], as \
                 `chain_tdo_side` (between the FPGA and TDO) and `chain_tdi_side` (between \
                 the FPGA and TDI).",
                chain.len()
            );
        } else {
            println!(
                "        note: {} devices are in the chain, but `chain_tdo_side` and \
                 `chain_tdi_side` in the target describe {expected}. Fix them to match.",
                chain.len()
            );
        }
    } else if let Some(want) = load_target(cli)?.idcode
        && let Some(hns_host::mpsse::Device::Id(got)) = chain.get(ours)
        // The top 4 bits are the silicon revision.
        && got & 0x0fff_ffff != want & 0x0fff_ffff
    {
        println!(
            "        note: device {ours} has idcode {got:#010x}, and the target expects \
             {want:#010x}. Check `chain_tdo_side` in the target, or the board."
        );
    }

    // Measure on the chain instead of looking it up, so unknown boards work.
    // This covers the whole chain, so the other devices' IRs add to ours.
    let others = cfg.chain.ir.tdo + cfg.chain.ir.tdi;
    match m.measure_ir_length().map_err(|e| e.to_string())? {
        Some(len) => {
            if others > 0 {
                println!("ir      {len} bits on the whole chain (measured)");
            } else {
                println!("ir      {len} bits (measured)");
            }
            if len as usize != cfg.ir_length as usize + others {
                if others > 0 {
                    println!(
                        "        note: the target gives {} bits: {} for the FPGA and {others} \
                         for the other devices. Fix `ir_length`, `chain_tdo_side` or \
                         `chain_tdi_side` in the target.",
                        cfg.ir_length as usize + others,
                        cfg.ir_length
                    );
                } else {
                    println!(
                        "        note: {} bits is being used instead. Set `ir_length = {len}` \
                         in the target, or pass --ir-length {len}. With more than one \
                         device, the bits are shared between them.",
                        cfg.ir_length
                    );
                }
            }
        }
        None => println!("ir      could not be measured (longer than 64 bits?)"),
    }

    let capture = m
        .scan_ir(cfg.user1_ir, cfg.ir_length)
        .map_err(|e| e.to_string())?;
    if !Mpsse::<Ftdi>::ir_length_looks_right(capture) {
        return Err(format!(
            "with --ir-length {} the IR captured {capture:#x}, and its low two bits are \
             not `01`.\n\
             IEEE 1149.1 fixes those two bits, so the length is wrong.",
            cfg.ir_length
        ));
    }
    println!("        capture {capture:#x}, as IEEE 1149.1 specifies");
    println!(
        "user ir {:#04x} (not checked here -- `id` is what confirms it)",
        cfg.user1_ir
    );
    Ok(())
}

/// Reads the system monitor through its JTAG instruction.
fn sysmon(cli: &Cli) -> Result<(), String> {
    let Some(target) = resolve_target(cli)? else {
        return Err(
            "`sysmon` needs to know the board: its IR value and the monitor type.\n\
             Pass --target naming the board."
                .to_string(),
        );
    };
    let jtag = hns_targets::jtag(&target);
    let Some(ir) = jtag.sysmon_ir else {
        return Err(format!(
            "`{}` does not say which IR value selects the system monitor.\n\
             Add `sysmon_ir` to its [jtag]. The device's BSDL lists it as `XADC_DRP` \
             (7-series) or `SYSMON_DRP` (UltraScale).",
            target.name
        ));
    };
    let family = &target.head.device.family;
    let Some(kind) = hns_host::sysmon::Kind::of_family(family) else {
        return Err(format!(
            "hio does not know the system monitor of the `{family}` family, so it cannot \
             convert what it reads.\n\
             Read the monitor in Vivado's hardware manager instead."
        ));
    };
    let cfg = resolve_probe(cli)?;
    let mut m = Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
        .map_err(|e| e.to_string())?;
    let capture = m.scan_ir(ir, cfg.ir_length).map_err(|e| e.to_string())?;
    if !Mpsse::<Ftdi>::ir_length_looks_right(capture) {
        return Err(format!(
            "the IR captured {capture:#x}, and its low two bits are not `01`.\n\
             The IR length ({}) is wrong, or the chain is. `hio probe` measures it.",
            cfg.ir_length
        ));
    }
    // Erasing or configuring the device restarts the monitor, and it reads 0
    // until its first conversion (measured: a few seconds after `erase`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let r = loop {
        let r = hns_host::sysmon::read_all(&mut m, kind, family == "zynq")
            .map_err(|e| e.to_string())?;
        if r.has_reading() {
            break r;
        }
        if std::time::Instant::now() >= deadline {
            return Err("the system monitor has no reading yet.\n\
                 It restarts when the device is erased or configured. Run `hio sysmon` \
                 again in a few seconds."
                .to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };

    let reference = if r.internal_ref {
        "internal"
    } else {
        "external"
    };
    println!("monitor   {} ({reference} reference)", kind.name());
    println!(
        "{:<10}{:>9}{:>9}{:>9}     codes (now min max)",
        "", "now", "min", "max"
    );
    for s in &r.sensors {
        let (now, max, min) = r.values(s);
        let (now_code, max_code, min_code) = hns_host::sysmon::Readings::codes(s);
        let (unit, digits) = if s.temperature { ("C", 1) } else { ("V", 3) };
        let show = |v: Option<f64>| match v {
            Some(v) => format!("{v:>9.digits$}"),
            None => format!("{:>9}", "?"),
        };
        println!(
            "{:<10}{}{}{}  {unit}  {now_code:#06x} {min_code:#06x} {max_code:#06x}",
            s.name,
            show(now),
            show(min),
            show(max)
        );
    }
    match kind {
        hns_host::sysmon::Kind::SysmonE1 => println!(
            "note      hio does not know the temperature conversion of SYSMONE1, so only \
             the codes are shown."
        ),
        // Measured on a VCU118 with no bitstream: the same codes, 4 C less in
        // Vivado. With the external reference (an AS02MC04) Vivado agreed.
        hns_host::sysmon::Kind::SysmonE4 if r.internal_ref => println!(
            "note      temp uses the formula of Xilinx's drivers. Vivado's hardware manager \
             can show a few degrees less for the same codes."
        ),
        hns_host::sysmon::Kind::SysmonE4 | hns_host::sysmon::Kind::Xadc => {}
    }
    if r.over_temperature {
        println!(
            "ALARM     the over-temperature alarm is set. Power the board off and check its \
             cooling."
        );
    }
    Ok(())
}

/// Bits shifted in ahead of the DNA. They come out right after it only if the
/// register is as long as the target says.
const DNA_MARK: u32 = 0xa5c3_5a3c;

/// Reads the DNA through its JTAG instruction.
fn dna(cli: &Cli) -> Result<(), String> {
    use hns_host::bridge::JtagIo;

    let Some(target) = resolve_target(cli)? else {
        return Err(
            "`dna` needs to know the board: the IR value that selects the DNA.\n\
             Pass --target naming the board."
                .to_string(),
        );
    };
    let jtag = hns_targets::jtag(&target);
    let (Some(ir), Some(bits)) = (jtag.dna_ir, jtag.dna_bits) else {
        return Err(format!(
            "`{}` does not say how to read the DNA.\n\
             Add `dna_ir` and `dna_bits` to its [jtag]. The device's BSDL lists the IR as \
             `FUSE_DNA` (with several SLRs, `FUSE_DNA_SLR<n>` of the master) and the \
             length as `DNA[<bits>]`.",
            target.name
        ));
    };
    let bits = bits as usize;
    if bits == 0 || bits > 128 {
        return Err(format!(
            "`dna_bits` of `{}` is {bits}, and hio reads 1 to 128 bits.\n\
             Check it against the BSDL.",
            target.name
        ));
    }
    let cfg = resolve_probe(cli)?;
    let mut m = Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
        .map_err(|e| e.to_string())?;
    let capture = m.scan_ir(ir, cfg.ir_length).map_err(|e| e.to_string())?;
    if !Mpsse::<Ftdi>::ir_length_looks_right(capture) {
        return Err(format!(
            "the IR captured {capture:#x}, and its low two bits are not `01`.\n\
             The IR length ({}) is wrong, or the chain is. `hio probe` measures it.",
            cfg.ir_length
        ));
    }
    let tdo = m.scan_dr(&dna_tdi(bits)).map_err(|e| e.to_string())?;
    let (dna, mark) = split_dna(&tdo, bits);
    if mark != DNA_MARK {
        return Err(format!(
            "the DNA register is not {bits} bits long: the bits shifted in ahead of it \
             came back as {mark:#010x}, not {DNA_MARK:#010x}.\n\
             Check `dna_ir` and `dna_bits` of `{}` against the BSDL.",
            target.name
        ));
    }
    println!("dna       {dna:#0width$x}", width = bits.div_ceil(4) + 2);
    println!("note      bit 0 is the first bit out of TDO");
    Ok(())
}

/// What to shift in: the mark, then zeros for the length of the DNA.
fn dna_tdi(bits: usize) -> Vec<bool> {
    let mut tdi: Vec<bool> = (0..32).map(|i| (DNA_MARK >> i) & 1 == 1).collect();
    tdi.resize(32 + bits, false);
    tdi
}

/// The DNA, bit 0 first out, and the 32 bits that came out after it.
fn split_dna(tdo: &[bool], bits: usize) -> (u128, u32) {
    let dna = tdo[..bits]
        .iter()
        .enumerate()
        .fold(0u128, |a, (i, &b)| a | (u128::from(b) << i));
    let mark = tdo[bits..bits + 32]
        .iter()
        .enumerate()
        .fold(0u32, |a, (i, &b)| a | (u32::from(b) << i));
    (dna, mark)
}

type DapLink = hns_host::adi::Dap<Mpsse<Ftdi>>;

/// Opens the probe with the scans padded for the DAP instead of the FPGA.
///
/// Every other TAP, the FPGA included, gets BYPASS. Returns the DAP and the
/// target's `mem_ap`.
fn open_dap(cli: &Cli) -> Result<(DapLink, Option<u8>), String> {
    let (cfg, mem_ap) = dap_probe(cli)?;
    let m = Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
        .map_err(|e| e.to_string())?;
    Ok((hns_host::adi::Dap::new(m), mem_ap))
}

/// The probe settings with the scans padded for the DAP, and the access
/// port of the system memory. Touches no probe.
fn dap_probe(cli: &Cli) -> Result<(ProbeConfig, Option<u8>), String> {
    let jtag = load_target(cli)?;
    let Some(dap) = jtag.dap.clone() else {
        return Err(
            "the target does not say where an ARM DAP is on the JTAG chain.\n\
             Add `dap = { side = \"tdi\", index = 0 }` to its [jtag] (side: which of \
             `chain_tdi_side` / `chain_tdo_side` holds it; index: 0 nearest the FPGA)."
                .to_string(),
        );
    };
    let mut cfg = resolve_probe(cli)?;
    let (tdo, tdi) = dap_sides(&jtag, &dap, cfg.ir_length)?;
    cfg.chain = hns_host::mpsse::Chain::new(&tdo, &tdi);
    cfg.ir_length = hns_host::adi::IR_LEN;
    Ok((cfg, dap.mem_ap))
}

/// The IR lengths of the other TAPs on each side of the DAP: (TDO side, TDI
/// side). The lists in the target count from the FPGA outwards.
fn dap_sides(
    jtag: &hns_targets::Jtag,
    dap: &hns_targets::Dap,
    fpga_ir: u8,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (own, other) = if dap.tdi_side {
        (&jtag.chain_tdi_side, &jtag.chain_tdo_side)
    } else {
        (&jtag.chain_tdo_side, &jtag.chain_tdi_side)
    };
    let Some(&len) = own.get(dap.index) else {
        return Err(format!(
            "`dap` says index {} on the {} side, and that side lists {} TAP(s).",
            dap.index,
            if dap.tdi_side { "TDI" } else { "TDO" },
            own.len()
        ));
    };
    if len != hns_host::adi::IR_LEN {
        return Err(format!(
            "the TAP that `dap` names has a {len}-bit IR; an ARM DAP has {}.",
            hns_host::adi::IR_LEN
        ));
    }
    // Toward the FPGA: the other side, the FPGA, and this side up to the DAP.
    let mut inner = other.clone();
    inner.push(fpga_ir);
    inner.extend_from_slice(&own[..dap.index]);
    let outer = own[dap.index + 1..].to_vec();
    Ok(if dap.tdi_side {
        (inner, outer)
    } else {
        (outer, inner)
    })
}

fn dap_cmd(cli: &Cli, cmd: &DapCmd) -> Result<(), String> {
    let (mut dap, mem_ap) = open_dap(cli)?;
    let e = |e: hns_host::adi::Error<_>| e.to_string();
    let idcode = dap.idcode().map_err(e)?;
    let pick = |arg: &ApArg| {
        arg.ap.or(mem_ap).ok_or_else(|| {
            "which access port reaches the memory is not known.\n\
             Pass --ap <n>, or add `mem_ap = <n>` to `dap` in the target. \
             `hio dap info` lists the ports."
                .to_string()
        })
    };
    match cmd {
        DapCmd::Info => {
            println!("dp      idcode {idcode:#010x}");
            dap.power_up().map_err(e)?;
            println!("        debug and system domains powered up");
            // APs are numbered from 0 with no gaps; the first empty IDR ends them.
            for ap in 0..=255u8 {
                let idr = dap.ap_read(ap, hns_host::adi::AP_IDR).map_err(e)?;
                if idr == 0 {
                    break;
                }
                let mark = if Some(ap) == mem_ap {
                    "  <- mem_ap"
                } else {
                    ""
                };
                println!("ap {ap:<4} {}{mark}", hns_host::adi::describe_idr(idr));
                // A MEM-AP's CSW says how its accesses look on the bus.
                if (idr >> 13) & 0xf == 8 {
                    let csw = dap.ap_read(ap, hns_host::adi::AP_CSW).map_err(e)?;
                    println!("        csw {csw:#010x}");
                }
            }
        }
        DapCmd::Read {
            addr,
            words,
            ap: arg,
        } => {
            let ap = pick(arg)?;
            dap.power_up().map_err(e)?;
            if let Some(csw) = arg.csw {
                dap.set_csw(ap, csw).map_err(e)?;
            }
            for row in (0..*words).step_by(4) {
                let at = addr.wrapping_add(row * 4);
                let mut line = format!("{at:#010x} ");
                for i in row..(*words).min(row + 4) {
                    let v = dap.read32(ap, addr.wrapping_add(i * 4)).map_err(e)?;
                    line.push_str(&format!(" {v:08x}"));
                }
                println!("{line}");
            }
        }
        DapCmd::Write {
            addr,
            values,
            ap: arg,
        } => {
            let ap = pick(arg)?;
            dap.power_up().map_err(e)?;
            if let Some(csw) = arg.csw {
                dap.set_csw(ap, csw).map_err(e)?;
            }
            for (i, v) in values.iter().enumerate() {
                dap.write32(ap, addr.wrapping_add(i as u32 * 4), *v)
                    .map_err(e)?;
            }
        }
        DapCmd::Ps7Init {
            file,
            no_post,
            ap: ap_arg,
        } => {
            let ap = pick(ap_arg)?;
            dap.power_up().map_err(e)?;
            if let Some(csw) = ap_arg.csw {
                dap.set_csw(ap, csw).map_err(e)?;
            }
            ps7_init(&mut dap, ap, file, !no_post)?;
        }
    }
    Ok(())
}

/// Runs a `ps7_init.tcl` through the DAP: the init stages, then, with
/// `post`, the post-configuration step (level shifters, PL reset).
fn ps7_init(dap: &mut DapLink, ap: u8, file: &std::path::Path, post: bool) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| read_error(file, e))?;
    let init = hns_host::ps7::Ps7Init::parse(&text)?;
    ps7_run(dap, ap, &init, post)
}

/// Runs the steps of a `ps7_init.tcl` through the DAP.
fn ps7_run<T: hns_host::adi::Tap>(
    dap: &mut hns_host::adi::Dap<T>,
    ap: u8,
    init: &hns_host::ps7::Ps7Init,
    post: bool,
) -> Result<(), String>
where
    T::Error: std::fmt::Debug,
{
    let code = dap
        .read32(ap, hns_host::ps7::PS_VERSION_ADDR)
        .map_err(|e| e.to_string())?
        >> 28;
    let ver = init.version(code).to_string();
    println!("silicon version code {code}: running the {ver} steps");
    let mut stages: Vec<&str> = hns_host::ps7::INIT.to_vec();
    if post {
        stages.push(hns_host::ps7::POST);
    }
    let mut mem = DapMem { dap, ap };
    for stage in stages {
        let steps = init.stage(stage, &ver)?;
        let started = std::time::Instant::now();
        hns_host::ps7::run(&mut mem, steps).map_err(|err| match err {
            hns_host::ps7::RunError::Mem(m) => format!("ps7_{stage}: {m}"),
            hns_host::ps7::RunError::Poll { addr, mask, last } => format!(
                "ps7_{stage}: {addr:#010x} never showed {mask:#x} (last {last:#010x}).\n\
                 A PLL did not lock or the DDR did not finish initialising: \
                 is this ps7_init.tcl for this board?"
            ),
        })?;
        println!(
            "  ps7_{stage:<22} {:>4} steps  {:.2} s",
            steps.len(),
            started.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

/// Whether the target's `dram` is a Zynq PS's memory, which the host sets
/// up after every programming.
fn uses_ps7(target: Option<&hns_targets::Target>) -> bool {
    target
        .and_then(hns_targets::dram)
        .is_some_and(|d| d.is_ps7())
}

/// Whether this design reaches the PS's memory, so the PS must be set up
/// after programming. A design that keeps to the PL (no `dram` bundle) does
/// not: `make` writes no `ps7_init.tcl` for it, and its map has no
/// calibration register.
fn ps7_needed(cli: &Cli, bitstream: &std::path::Path) -> bool {
    let beside = bitstream
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("ps7_init.tcl")
        .is_file();
    beside
        || find_regs_opt(cli).ok().flatten().is_some_and(|(_, map)| {
            map.registers
                .iter()
                .any(|r| r.role.as_deref() == Some("calib"))
        })
}

/// Sets the PS up after programming, from the `ps7_init.tcl` beside the
/// bitstream (`make` puts it there, and `make zip` takes it along).
///
/// The PS is set up only by software, after every power-up. Until then its
/// DDR hangs the bus when touched, so programming is not done without it.
fn ps7_after_program(cli: &Cli, bitstream: &std::path::Path) -> Result<(), String> {
    let file = bitstream
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("ps7_init.tcl");
    if !file.is_file() {
        return Err(format!(
            "the bitstream is in, but the PS is not set up: {} is not there.\n\
             The harness reaches its memory through the Zynq's PS, which software sets up \
             after every power-up. `make` writes ps7_init.tcl beside the bitstream, and \
             `make zip` takes it along. Put it there, or run \
             `hio dap ps7-init <ps7_init.tcl>` yourself.",
            file.display()
        ));
    }
    let (mut dap, mem_ap) = open_dap(cli)?;
    let Some(ap) = mem_ap else {
        return Err(
            "the PS must be set up, and the target's `dap` has no `mem_ap`.\n\
             Add the access port of the system memory (`hio dap info` lists them)."
                .to_string(),
        );
    };
    dap.power_up().map_err(|e| e.to_string())?;
    println!("setting the PS up from {}", file.display());
    ps7_init(&mut dap, ap, &file, true)
}

/// Only clears the configuration memory. This checks the JPROGRAM IR value on
/// its own.
fn erase(cli: &Cli) -> Result<(), String> {
    let jtag = load_target(cli)?;
    let Some(jprogram) = jtag.jprogram_ir else {
        return Err("the target does not say which IR value selects JPROGRAM.\n\
             Pass --target naming the board."
            .to_string());
    };
    let cfg = resolve_probe(cli)?;
    let mut m = Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
        .map_err(|e| e.to_string())?;
    hns_host::config::erase(
        &mut m,
        jprogram,
        cfg.ir_length,
        hns_host::config::ERASE_WAIT,
    )
    .map_err(|e| e.to_string())?;
    println!(
        "sent JPROGRAM (ir {jprogram:#04x}).\n\
         If the board was running a harness, its heartbeat UART should stop now. That \
         confirms it was really JPROGRAM."
    );
    Ok(())
}

/// Finds the bitstream when `program` is given no file.
///
/// `gen` writes it to `syn/output/`, whose parent holds `regs.json`. So once
/// the map is found, the bitstream is found too.
///
/// A `.bit` wins over a `.svf`: `make svf` writes the `.svf` from the `.bit`,
/// so the two are the same design. Only with no `.bit` is a single `.svf`
/// taken. With two or more of the same kind it lists them and refuses.
/// Silently writing the wrong one leaves a board that does not work, with no
/// clue why.
fn beside_the_map(cli: &Cli) -> Result<PathBuf, String> {
    let (map_path, _) = find_regs(cli)?;
    bitstream_beside(&map_path)
}

/// Looks next to the map. Kept apart from reading the map, so it can be tested
/// without a board or a real `regs.json`.
fn bitstream_beside(map_path: &str) -> Result<PathBuf, String> {
    let root = std::path::Path::new(&map_path)
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let dir = root.join("syn").join("output");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| {
            format!(
                "no bitstream was named, and {} cannot be read ({e}).\n\
                 `make -C {}/syn bit` writes one there, or name the file.",
                dir.display(),
                root.display()
            )
        })?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("bit") || e.eq_ignore_ascii_case("svf"))
        })
        .collect();
    found.sort();
    let is_bit = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bit"));
    if found.iter().any(is_bit) {
        found.retain(is_bit);
    }
    match found.len() {
        1 => {
            println!("using {}", found[0].display());
            Ok(found.remove(0))
        }
        0 => Err(format!(
            "no bitstream was named, and there is none in {}.\n\
             `make -C {}/syn bit` writes one there, or name the file.",
            dir.display(),
            root.display()
        )),
        _ => Err(format!(
            "no bitstream was named, and {} holds several:\n{}\n\
             Name the one to write.",
            dir.display(),
            found
                .iter()
                .map(|p| format!("  {}", p.display()))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

/// Writes a bitstream over JTAG, without Vivado.
fn program(
    cli: &Cli,
    file: &PathBuf,
    allow_any_device: bool,
    erase_wait_ms: u64,
) -> Result<(), String> {
    if file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svf"))
    {
        return play_svf(cli, file);
    }

    let bytes = std::fs::read(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let bit = hns_host::bitstream::parse(&bytes).map_err(|e| e.to_string())?;
    println!("{}  {}  {} {}", bit.top(), bit.part, bit.date, bit.time);

    let target = resolve_target(cli)?;
    let (m, cfg) = configure(
        cli,
        target.as_ref(),
        &bit,
        allow_any_device,
        std::time::Duration::from_millis(erase_wait_ms),
    )?;

    // A Zynq's PS memory needs the PS set up, through the DAP. The probe is
    // released for that and opened again after.
    let ps7 = uses_ps7(target.as_ref()) && ps7_needed(cli, file);
    let mut m = if ps7 {
        drop(m);
        ps7_after_program(cli, file)?;
        Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
            .map_err(|e| e.to_string())?
    } else {
        m
    };

    // If the bitstream is a harness, the window returning the magic is the
    // strongest proof that it worked.
    //
    // Reuse the same handle. Reopening clashes with the one still held and
    // fails with `interface is busy`.
    match after_config_map(cli, "configuration finished") {
        Some(map) => {
            hns_host::program::select_window(&mut m, &cfg)?;
            set_update_gap(cli, &map, &mut m);
            let mut bus = Bus::Jtag(Bridge::new(m, map.addr_bits() as u32));
            if ps7 {
                id_after_ps7(&mut bus, &map)
            } else {
                id(&mut bus, &map)
            }
        }
        None => Ok(()),
    }
}

/// Checks the bitstream's device against the target and sends it over JTAG.
/// Answers the probe, still open.
fn configure(
    cli: &Cli,
    target: Option<&hns_targets::Target>,
    bit: &hns_host::bitstream::Bitstream,
    allow_any_device: bool,
    erase_wait: std::time::Duration,
) -> Result<(Mpsse<Ftdi>, ProbeConfig), String> {
    let plan = config_plan(target, bit, allow_any_device)?;
    let cfg = resolve_probe(cli)?;
    let m = send_planned(&cfg, &plan, bit, erase_wait)?;
    Ok((m, cfg))
}

/// Opens the probe and sends a bitstream already checked. Answers the probe,
/// still open.
fn send_planned(
    cfg: &ProbeConfig,
    plan: &hns_host::program::Plan,
    bit: &hns_host::bitstream::Bitstream,
    erase_wait: std::time::Duration,
) -> Result<Mpsse<Ftdi>, String> {
    let mut m = Mpsse::attach(Ftdi::open(cfg).map_err(|e| e.to_string())?, cfg)
        .map_err(|e| e.to_string())?;
    let start = std::time::Instant::now();
    hns_host::program::send(&mut m, plan, cfg.ir_length, bit, erase_wait)?;
    sent(bit, start);
    Ok(m)
}

/// Reports how long sending the bitstream took.
fn sent(bit: &hns_host::bitstream::Bitstream, start: std::time::Instant) {
    println!(
        "sent {} bytes in {:.2} s",
        bit.data.len(),
        start.elapsed().as_secs_f64()
    );
}

/// Checks the bitstream's device against the target, and works out the IR
/// values and which part of the bitstream goes where. Touches no probe.
fn config_plan(
    target: Option<&hns_targets::Target>,
    bit: &hns_host::bitstream::Bitstream,
    allow_any_device: bool,
) -> Result<hns_host::program::Plan, String> {
    let plan = hns_host::program::plan(target, bit, allow_any_device)?;
    if let Some(warning) = &plan.warning {
        eprintln!("warning: {warning}");
    }
    Ok(plan)
}

/// `id`, given a moment to come back after the PS was set up.
///
/// Setting the PS up rewrites its MIO, and on the PYNQ-Z1 the PL clock comes
/// from the Ethernet PHY on those pins: the window stopped for a moment
/// after ps7_init and the first read was dropped as busy (measured). So it
/// is tried again for a short while before it counts as a failure.
fn id_after_ps7(bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
    let started = std::time::Instant::now();
    loop {
        match id(bus, map) {
            Ok(()) => return Ok(()),
            Err(_) if started.elapsed() < PS7_SETTLE => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
}

/// How long the window may take to come back after ps7_init.
const PS7_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Finds the map used to check the board after configuration.
///
/// Configuration itself succeeded, so a missing map is not an error. If the
/// map could not be read, say why. "Not found" would tell someone who already
/// passed `--regs` to pass `--regs`. With `--no-verify` nothing is checked or
/// said: the bitstream need not be a harness.
fn after_config_map(cli: &Cli, what: &str) -> Option<RegisterMap> {
    if cli.no_verify {
        return None;
    }
    match find_regs_opt(cli) {
        Ok(Some((_, map))) => Some(map),
        Ok(None) => {
            println!(
                "{what}, but it was not checked: no register map was found (looked for {}).\n\
                 Pass --regs with the map for this bitstream to check that the window \
                 answers.",
                match &cli.regs {
                    Some(path) => path.as_str(),
                    None => REGS_PLACES,
                }
            );
            None
        }
        Err(e) => {
            println!("{what}, but it was not checked: {e}");
            None
        }
    }
}

/// Replays an SVF as it is.
///
/// The configuration steps come from the file, not from the target
/// description, so it works on a device this build does not know. Vivado
/// writes an SVF without a board, so the FPGA host needs no Vivado.
fn play_svf(cli: &Cli, file: &PathBuf) -> Result<(), String> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;

    let cfg = resolve_probe(cli)?;
    let mut m = Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
        .map_err(|e| e.to_string())?;

    let total: u64 = text
        .split(';')
        .filter_map(|s| {
            let w: Vec<&str> = s.split_whitespace().collect();
            match w.first() {
                Some(&"SDR") | Some(&"SIR") => w.get(1)?.parse::<u64>().ok(),
                _ => None,
            }
        })
        .sum();
    println!("{} : {total} bits to shift", file.display());

    let start = std::time::Instant::now();
    let mut shown = 0u64;
    let mut player = hns_host::svf::Player::new(&mut m);
    player
        .run(&text, |done| {
            // Every 1%. It takes long, and with no output it looks stuck.
            if total > 0 && done * 100 / total > shown {
                shown = done * 100 / total;
                eprint!("\r  {shown}%");
            }
        })
        .map_err(|e| e.to_string())?;
    eprintln!("\r  done in {:.1} s", start.elapsed().as_secs_f64());

    // As after a `.bit`: a Zynq's PS memory needs the PS set up.
    let ps7 = uses_ps7(resolve_target(cli).ok().flatten().as_ref()) && ps7_needed(cli, file);
    let mut m = if ps7 {
        drop(m);
        ps7_after_program(cli, file)?;
        Mpsse::attach(Ftdi::open(&cfg).map_err(|e| e.to_string())?, &cfg)
            .map_err(|e| e.to_string())?
    } else {
        m
    };

    // Check that the harness answers.
    match after_config_map(cli, "the SVF replayed without complaint") {
        Some(map) => {
            hns_host::program::select_window(&mut m, &cfg)?;
            set_update_gap(cli, &map, &mut m);
            let mut bus = Bus::Jtag(Bridge::new(m, map.addr_bits() as u32));
            if ps7 {
                id_after_ps7(&mut bus, &map)
            } else {
                id(&mut bus, &map)
            }
        }
        None => Ok(()),
    }
}

/// Where to look for `regs.json`.
///
/// Fixed default places keep a written procedure portable. A path typed each
/// time only works on the machine it was typed on.
///
/// `gen --out-dir hns/<board>` puts the map one level deeper. When only one
/// such map exists, it is the one meant; with several, guessing could pick
/// another board's map, so the user is asked.
fn regs_candidates(cli: &Cli) -> Result<Vec<String>, String> {
    match &cli.regs {
        Some(p) => Ok(vec![p.clone()]),
        None => regs_candidates_in(std::path::Path::new(".")),
    }
}

/// The default places, under `root`. The paths returned are relative to it.
fn regs_candidates_in(root: &std::path::Path) -> Result<Vec<String>, String> {
    let fixed = vec!["regs.json".to_string(), "hns/regs.json".to_string()];
    if fixed.iter().any(|p| root.join(p).is_file()) {
        return Ok(fixed);
    }
    let mut nested: Vec<String> = std::fs::read_dir(root.join("hns"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("regs.json").is_file())
        .map(|entry| format!("hns/{}/regs.json", entry.file_name().to_string_lossy()))
        .collect();
    nested.sort();
    match nested.as_slice() {
        [] | [_] => Ok(fixed.into_iter().chain(nested).collect()),
        many => Err(format!(
            "there are {} register maps under hns/, and hio will not guess which board \
             this is:\n{}\nPass one with --regs, or run hio in its directory.",
            many.len(),
            many.iter()
                .map(|p| format!("    {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

/// The places `regs_candidates` looks, for messages.
const REGS_PLACES: &str = "regs.json, hns/regs.json, hns/*/regs.json";

/// Reads the map. "Missing" and "unreadable" are different results.
///
/// `Ok(None)` means only that no candidate exists. A file that exists but has
/// the wrong version or is broken gives `Err` with the reason. Mixing the two
/// turns a stale `regs.json` into "no map found", and tells someone who passed
/// `--regs` to pass `--regs`.
fn read_map(candidates: &[String]) -> Result<Option<(String, RegisterMap)>, String> {
    for path in candidates {
        if !std::path::Path::new(path).is_file() {
            continue;
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
        let map = RegisterMap::from_json(&text).map_err(|e| format!("{path}: {e}"))?;
        return Ok(Some((path.clone(), map)));
    }
    Ok(None)
}

/// Like `find_regs`, but a missing map is `Ok(None)`. An unreadable map is
/// still an error with its reason.
fn find_regs_opt(cli: &Cli) -> Result<Option<(String, RegisterMap)>, String> {
    read_map(&regs_candidates(cli)?)
}

fn find_regs(cli: &Cli) -> Result<(String, RegisterMap), String> {
    let candidates = regs_candidates(cli)?;
    match read_map(&candidates)? {
        Some(found) => Ok(found),
        None => Err(format!(
            "no register map was found (looked for {}).\n\
             `veryl harness gen` writes one into hns/. Run from the project directory, \
             copy regs.json here, or pass --regs.",
            match &cli.regs {
                Some(path) => path.as_str(),
                None => REGS_PLACES,
            }
        )),
    }
}

/// Stops when the map was generated from a target file. The map does not
/// record which file (`RegisterMap::target_source`), so the user must pass it.
///
/// Older generators wrote the file path into `target`. Looking it up as a
/// name always fails without pointing at `regs.json`, so it is caught here.
/// The recorded path is not used: the file may have changed since generation.
fn file_origin(path: &str, map: &RegisterMap) -> Result<(), String> {
    let legacy = map
        .target
        .as_deref()
        .filter(|target| map.target_source.is_none() && target.ends_with(".toml"));
    if map.target_source.as_deref() == Some("file") {
        return Err(format!(
            "{path} was generated from a target file, and does not record which one.\n\
             Pass the same file: hio --target-file <path> <command>"
        ));
    }
    if let Some(file) = legacy {
        return Err(format!(
            "{path} was generated from the target file {file}, not from a board name.\n\
             Pass the file: hio --target-file {file} <command>\n\
             Or regenerate {path} with this veryl-harness, and pass the file each time."
        ));
    }
    Ok(())
}

/// Resolves `--target` / `--target-file`. `None` when neither is given and the
/// map records no target.
fn resolve_target(cli: &Cli) -> Result<Option<hns_targets::Target>, String> {
    // Without a flag, use the target recorded in `regs.json`. The map belongs
    // to one bitstream, which was built for one board.
    //
    // An unreadable map is an error. A silent `None` would report "no target
    // given" instead of pointing at the stale `regs.json`.
    let from_map = if cli.target.is_none() && cli.target_file.is_none() {
        match find_regs_opt(cli)? {
            Some((path, map)) => {
                file_origin(&path, &map)?;
                map.target
            }
            None => None,
        }
    } else {
        None
    };
    match (&cli.target, &cli.target_file, &from_map) {
        (Some(name), _, _) | (None, None, Some(name)) => {
            hns_targets::resolve(name, &cli.target_patch)
                .map(Some)
                .map_err(|e| format!("{:?}", miette::Report::new(e)))
        }
        (None, Some(path), _) => hns_targets::load_file(path, &cli.target_patch)
            .map(Some)
            .map_err(|e| format!("{:?}", miette::Report::new(e))),
        (None, None, None) => Ok(None),
    }
}

/// Says where the file was looked for. A relative path in a script starts from
/// the current directory, not from the script, so a file placed next to the
/// script is not found when the script runs from elsewhere.
fn read_error(file: &std::path::Path, err: std::io::Error) -> String {
    if file.is_absolute() {
        return format!("cannot read {}: {err}", file.display());
    }
    let here = std::env::current_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_else(|_| ".".to_string());
    format!(
        "cannot read {}: {err}\n\
         Relative paths start from the current directory ({here}), not from the file \
         that names them. Run from the data's directory, or use an absolute path.",
        file.display()
    )
}

/// Prints the completion script. It touches neither the probe nor `regs.json`.
///
/// Only subcommand and option names are completed. Register names would need
/// dynamic completion, which is an unstable API and would open USB on every TAB.
fn completions(shell: Shell) -> Result<(), String> {
    use std::io::Write;

    // Generate into a Vec first. With stdout passed directly, a closed pipe
    // (`hio completions zsh | head`) panics inside clap_complete (`expect`).
    // A closed pipe is not an error.
    let mut out = Vec::new();
    let mut cmd = with_help_flags(<Cli as clap::CommandFactory>::command());
    let name = cmd.get_name().to_string();
    clap_complete::generate(shell, &mut cmd, name, &mut out);

    match std::io::stdout().write_all(&out) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("could not write the completion script: {e}")),
    }
}

/// Commands left out of the short help. `--list` and completions still show them.
const RARE_COMMANDS: &[&str] = &["dma-fire", "dna"];

fn run() -> Result<(), String> {
    // Both are answered before parsing: clap would ask for a command first.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        print!("{}", command_list());
        return Ok(());
    }
    if args == ["help", "options"] {
        print!("{}", options_help());
        return Ok(());
    }
    // clap's `help` prints the long help; `hio help` should match `hio --help`.
    if args == ["help"] {
        return short_help_command()
            .print_help()
            .map_err(|e| format!("could not print the help: {e}"));
    }
    let matches = short_help_command().get_matches();
    let cli =
        <Cli as clap::FromArgMatches>::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    if cli.cmd.is_none() {
        return shell(&cli);
    }
    run_cli(cli)
}

/// The command as parsed: the short help lists the common commands and ends
/// the list with a pointer to `--list`, the way `cargo --help` does.
fn short_help_command() -> clap::Command {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    for name in RARE_COMMANDS {
        cmd = cmd.mut_subcommand(*name, |s| s.hide(true));
    }
    cmd = with_help_flags(cmd);
    let width = cmd
        .get_subcommands()
        .filter(|s| !s.is_hide_set())
        .map(|s| s.get_name().len())
        .chain(["help".len()])
        .max()
        .unwrap_or(0);
    let header = cmd.get_styles().get_header();
    let heading = |text: &str| format!("{}{text}{}", header.render(), header.render_reset());
    let template = format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{}\n{{subcommands}}\n  {:width$}  See all commands with --list\n\n{}\n{{options}}{{after-help}}",
        heading("Commands:"),
        "...",
        heading("Options:"),
    );
    cmd.help_template(template)
}

/// Gives every command under `hio` its own `-h` / `--help`. Turning the help
/// flag off on `hio` turns it off below too. There `--help` is the long help,
/// the same as `hio help <command>`; only `hio --help` stays short.
fn with_help_flags(cmd: clap::Command) -> clap::Command {
    let names: Vec<String> = cmd
        .get_subcommands()
        .map(|s| s.get_name().to_string())
        .collect();
    names.iter().fold(cmd, |cmd, name| {
        cmd.mut_subcommand(name, |sub| {
            with_help_flags(sub).arg(
                clap::Arg::new("help")
                    .short('h')
                    .long("help")
                    .action(clap::ArgAction::Help)
                    .help("Print help"),
            )
        })
    })
}

/// `hio --list`: every command, one line each.
fn command_list() -> String {
    use clap::CommandFactory;
    let cmd = Cli::command();
    let subs: Vec<_> = cmd.get_subcommands().collect();
    let width = subs.iter().map(|s| s.get_name().len()).max().unwrap_or(0);
    let mut out = String::from("Commands:\n");
    for s in subs {
        let about = s.get_about().map(|a| a.to_string()).unwrap_or_default();
        out.push_str(&format!("  {:width$}  {about}\n", s.get_name()));
    }
    out
}

/// `hio help options`: every option before the command, with its full text.
fn options_help() -> String {
    use clap::CommandFactory;
    let mut cmd = Cli::command()
        .help_template("Options, given before the command:\n\n{options}\n")
        .color(clap::ColorChoice::Never);
    cmd.render_long_help().to_string()
}

/// Split from `run` so tests can check that refusals happen before the board
/// is touched.
fn run_cli(mut cli: Cli) -> Result<(), String> {
    let cmd = cli
        .cmd
        .take()
        .expect("`run` opens the prompt when there is no command");
    if let Cmd::Run { file } = &cmd {
        return run_script(&cli, file);
    }
    if let Cmd::Completions { shell } = cmd {
        return completions(shell);
    }
    if matches!(cmd, Cmd::Targets) {
        return targets();
    }
    if matches!(cmd, Cmd::Hostmem(_)) {
        return Err(
            "`hostmem` holds the page only while a procedure file or the prompt runs; as one \
             command it would free it at once.\n\
             Put the steps in a file for `hio run`, or type them at the prompt (`hio -p`)."
                .to_string(),
        );
    }
    if cli.connect.is_some() {
        refuse_over_connect(&cmd)?;
    }
    // The card moves data only over PCIe. Allowing `--dma` over JTAG would
    // test PCIe while the user thinks they test JTAG. A server says how it
    // reaches the window only once connected, so `route` checks that case.
    let forced = match &cmd {
        Cmd::Memtest { dma: true, .. } => Some("memtest"),
        Cmd::Load { dma: true, .. } => Some("load"),
        _ => None,
    };
    if let Some(command) = forced
        && cli.connect.is_none()
        && cli.transport_name() != "pcie"
    {
        return Err(not_over_pcie(cli.transport_name(), command));
    }
    // Parallel reads help only over PCIe. JTAG is one cable, so more threads
    // only wait longer. Refuse, or the numbers read as a bug.
    let asked_threads = match &cmd {
        Cmd::Bench { threads, .. } => Some(*threads),
        Cmd::Memtest { threads, .. } => *threads,
        _ => None,
    };
    if let Some(threads) = asked_threads
        && threads > 1
        && cli.transport_name() != "pcie"
    {
        return Err(format!(
            "`--threads` only does anything over PCIe, and this is {}.\n\
             Over JTAG, batching cuts round trips instead, and `bench` already batches \
             (`--reads`).\n\
             Add `-p` to measure the PCIe path.",
            cli.transport_name()
        ));
    }
    // Do not silently fall back to JTAG. Programming, erasing and SVF walk
    // the TAP and have no BAR equivalent. Without this, `--transport pcie`
    // would quietly use JTAG.
    if cli.transport_name() == "pcie" {
        let only_jtag = match &cmd {
            Cmd::Probe => Some("probe"),
            Cmd::Sysmon => Some("sysmon"),
            Cmd::Dna => Some("dna"),
            Cmd::Dap(_) => Some("dap"),
            Cmd::Program { .. } => Some("program"),
            Cmd::Erase => Some("erase"),
            _ => None,
        };
        if let Some(name) = only_jtag {
            return Err(format!(
                "`{name}` walks the JTAG TAP, so it cannot run over PCIe.\n\
                 Run it without `--transport pcie`. The JTAG cable works on a PCIe \
                 design too.\n\
                 After programming a live endpoint, remove the device and rescan the bus \
                 as root, or the machine keeps the old BARs."
            ));
        }
    }

    if matches!(cmd, Cmd::Probe) {
        return probe(&cli);
    }
    if matches!(cmd, Cmd::Sysmon) {
        return sysmon(&cli);
    }
    if matches!(cmd, Cmd::Dna) {
        return dna(&cli);
    }
    if let Cmd::Dap(dap) = &cmd {
        return dap_cmd(&cli, dap);
    }
    if let Cmd::Program {
        file,
        allow_any_device,
        erase_wait_ms,
    } = &cmd
    {
        let file = match file {
            Some(f) => f.clone(),
            None => beside_the_map(&cli)?,
        };
        if cli.connect.is_some() {
            return program_remote(&cli, &file, *erase_wait_ms);
        }
        return program(&cli, &file, *allow_any_device, *erase_wait_ms);
    }
    if matches!(cmd, Cmd::Erase) {
        return erase(&cli);
    }

    let (map_path, map) = find_regs(&cli)?;

    // `check` opens the window itself, so a window that does not open is one
    // line of its report.
    if matches!(cmd, Cmd::Check) {
        return check(&cli, &map_path, &map);
    }

    // A missing requester is known from the map. Check before opening, or the
    // error would be about the probe.
    if matches!(cmd, Cmd::DmaFire { .. }) {
        require_requester(&map)?;
    }

    let mut bus = open_bus(&cli, &map_path, &map)?;

    // Always check the identity first. Many probe values can come from
    // defaults, and a wrong one silently reaches something else. It costs
    // one round trip.
    if !cli.no_verify && !matches!(cmd, Cmd::Id) {
        bus.check_identity(&map)?;
    }

    match cmd {
        Cmd::Targets
        | Cmd::Probe
        | Cmd::Sysmon
        | Cmd::Dna
        | Cmd::Dap(_)
        | Cmd::Program { .. }
        | Cmd::Erase
        | Cmd::Run { .. }
        | Cmd::Check
        | Cmd::Hostmem(_)
        | Cmd::Completions { .. } => {
            unreachable!("handled above")
        }
        Cmd::Serve { listen } => serve(&cli, &mut bus, &map, &listen),
        Cmd::Id => id(&mut bus, &map),
        Cmd::Read { who, at, words } => do_read(&mut bus, &map, &who, at, words),
        Cmd::Write { who, values } => do_write(&mut bus, &map, &who, &values),
        Cmd::Wait {
            who,
            values,
            mask,
            timeout,
        } => do_wait(&mut bus, &map, &who, &values, mask, timeout),
        Cmd::Dump => dump(&mut bus, &map),
        Cmd::Reset { hold, release } => reset(&mut bus, &map, hold, release),
        Cmd::Drain { bundle, max, text } => drain(&mut bus, &map, &bundle, max, text),
        Cmd::Trace(ref cmd) => trace(&mut bus, &map, cmd),
        Cmd::Count(ref cmd) => count(&mut bus, &map, cmd),
        Cmd::Gt(ref cmd) => gt(&mut bus, &map, cmd),
        Cmd::Memtest {
            ref bundle,
            base,
            size,
            seed,
            threads,
            pio,
            dma,
        } => memtest(
            &mut bus, &map, &cli, bundle, base, size, seed, threads, pio, dma,
        ),
        Cmd::Load {
            ref bundle,
            ref file,
            at,
            base,
            verify,
            pio,
            dma,
        } => load(
            &mut bus, &map, &cli, bundle, file, at, base, verify, pio, dma,
        ),
        Cmd::Bench {
            suite: true,
            ref json,
            ..
        } => bench_suite(&mut bus, &map, &cli, json.as_deref()),
        Cmd::Bench {
            reads,
            repeat,
            bundle,
            both,
            base,
            size,
            threads,
            ..
        } => bench(
            &mut bus,
            &map,
            bundle.as_deref(),
            reads,
            repeat,
            both,
            base,
            size,
            threads,
        ),
        Cmd::Cpu(CpuCmd::Boot {
            ref elf,
            halt,
            catch,
            verify,
            zero,
            ref attach,
            ref args,
        }) => {
            if !args.is_empty() {
                eprintln!(
                    "warning: the firmware cannot receive arguments; ignoring {}",
                    args.join(" ")
                );
            }
            let code = boot(
                &cli,
                &mut bus,
                &map,
                elf,
                attach,
                Start::Load {
                    halt,
                    catch,
                    verify,
                    zero,
                },
            )?;
            exit_with(code)
        }
        Cmd::Cpu(CpuCmd::Console {
            ref elf,
            ref attach,
        }) => {
            let code = boot(&cli, &mut bus, &map, elf, attach, Start::Attach)?;
            exit_with(code)
        }
        Cmd::Cpu(CpuCmd::Wait {
            ref elf,
            ref attach,
        }) => {
            let code = cpu_wait(&cli, &mut bus, &map, elf.as_ref(), attach)?;
            exit_with(code)
        }
        Cmd::Cpu(ref cmd @ (CpuCmd::Save { .. } | CpuCmd::Restore { .. })) => {
            checkpoint(&cli, &mut bus, &map, cmd)
        }
        Cmd::Cpu(ref cmd) => cpu_debug(&mut bus, &map, cmd, None),
        Cmd::DmaFire {
            ref bundle,
            at,
            len,
            seed,
            expect_fault,
            mps,
            to_card,
            pcie_addr,
        } => dma_fire(
            &mut bus,
            &map,
            &cli,
            bundle.as_deref(),
            DmaFireArgs {
                at,
                len,
                seed,
                expect_fault,
                mps,
                to_card,
                pcie_addr,
            },
        ),
    }
}

impl Cli {
    /// The transport to use. JTAG by default.
    ///
    /// `-p` is short for `--transport pcie`, which is typed under sudo every
    /// time. A multi-letter short form like `-pcie` is not possible: it parses
    /// as `-p -c -i -e`.
    fn transport_name(&self) -> &str {
        if self.pcie {
            "pcie"
        } else if self.connect.is_some() {
            "a server (--connect)"
        } else {
            self.transport.as_deref().unwrap_or("jtag")
        }
    }
}

/// Checks that the server serves what regs.json describes, before any batch.
/// `from` says where its address came from.
fn check_server(
    cli: &Cli,
    link: &hns_host::hns2::Link,
    map: &RegisterMap,
    from: &str,
) -> Result<(), String> {
    let info = link.info();
    let sim = map.target.as_deref() == Some(hns_targets::SIM);
    let serves = match info.kind.as_str() {
        "sim" => "a simulation".to_string(),
        _ => format!(
            "a board ({})",
            info.target.as_deref().unwrap_or("target not named")
        ),
    };
    let fits = if sim {
        info.kind == "sim"
    } else {
        info.kind != "sim"
            && (info.target.is_none() || map.target.is_none() || info.target == map.target)
    };
    if !fits {
        return Err(format!(
            "the server at {from} serves {serves}, and regs.json is for {}.\n\
             Pass the regs.json the server uses (copy it from the server's machine).",
            map.target.as_deref().unwrap_or("a target file")
        ));
    }
    if let Some(hash) = info.map_hash
        && hash != map.map_hash
        && !cli.no_verify
    {
        return Err(format!(
            "the server at {from} uses a regs.json with map hash {hash:#010x}, and this one \
             has {:#010x}.\n\
             Pass the regs.json the server uses (copy it from the server's machine), or \
             put this design on the board: `hio --connect {from} program`.",
            map.map_hash
        ));
    }
    Ok(())
}

/// Refuses what a server cannot do for a client: it passes on batches for
/// the window, and programs a bitstream, and nothing else.
fn refuse_over_connect(cmd: &Cmd) -> Result<(), String> {
    let cable = match cmd {
        Cmd::Probe => Some("probe"),
        Cmd::Sysmon => Some("sysmon"),
        Cmd::Dna => Some("dna"),
        Cmd::Dap(_) => Some("dap"),
        Cmd::Program {
            file: Some(file), ..
        } if file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svf")) =>
        {
            Some("program <svf>")
        }
        Cmd::Erase => Some("erase"),
        _ => None,
    };
    if let Cmd::Program {
        allow_any_device: true,
        ..
    } = cmd
    {
        return Err(
            "`--allow-any-device` does not go through `--connect`: the server checks the \
             bitstream against the board it serves.\n\
             Run `hio program` on the machine the board is on."
                .to_string(),
        );
    }
    if let Some(name) = cable {
        return Err(format!(
            "`{name}` works on the JTAG cable, and `--connect` reaches only the window.\n\
             Run it on the machine the board is on."
        ));
    }
    if matches!(cmd, Cmd::DmaFire { .. }) {
        return Err(
            "`dma-fire` brings the card's DMA up on the machine it is in, and `--connect` \
             reaches only the window.\n\
             Run it on the machine the board is on."
                .to_string(),
        );
    }
    if matches!(cmd, Cmd::Serve { .. }) {
        return Err("`serve` opens the window on this machine; drop `--connect`.".to_string());
    }
    Ok(())
}

/// `hio serve`: passes batches from clients to the window, until Ctrl-C.
fn serve(cli: &Cli, bus: &mut Bus, map: &RegisterMap, listen: &str) -> Result<(), String> {
    use hns_host::hns2;

    if map.target.as_deref() == Some(hns_targets::SIM) {
        return Err(
            "a simulation serves its window itself: start it with `veryl harness sim --addr`.\n\
             `hio serve` is for a board."
                .to_string(),
        );
    }
    let info = hns2::Info {
        server: format!("hio {}", env!("CARGO_PKG_VERSION")),
        kind: "board".to_string(),
        target: map.target.clone(),
        master: bus.master().to_string(),
        map_hash: Some(map.map_hash),
        max_ops: hns2::MAX_OPS,
        program_files: program_files(bus, resolve_target(cli)?.as_ref()),
    };
    // The config space is saved while the card answers, to be written back
    // after programming.
    let card = match &*bus {
        Bus::Pcie(bar) => {
            let mut card = hns_host::program::Card::new(&bar.info().bdf);
            let _ = card.save();
            Some(card)
        }
        _ => None,
    };
    let listener = std::net::TcpListener::bind(listen)
        .map_err(|e| format!("cannot listen on {listen}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    println!(
        "hio: serving {} over {} on {local}; Ctrl-C stops",
        map.dut, info.master
    );
    if !local.ip().is_loopback() {
        eprintln!("warning: {local} is reachable from other machines, and HNS2 has no password");
    }
    if !cli.no_verify {
        close_steering(bus, map)?;
    }
    let mut window = BoardWindow {
        cli,
        bus,
        map: map.clone(),
        info,
        card,
        pages: HostPages::default(),
    };
    hns2::serve(listener, &mut window, |line| println!("hio: {line}")).map_err(|e| e.to_string())
}

/// The name of a Zynq-7000's PS setup, beside the bitstream.
const PS7_INIT_FILE: &str = "ps7_init.tcl";

/// The files `hio serve` asks for with a bitstream: those `hio program`
/// reads from beside it on this board.
fn program_files(bus: &Bus, target: Option<&hns_targets::Target>) -> Vec<String> {
    match bus {
        Bus::Jtag(_) if uses_ps7(target) => vec![PS7_INIT_FILE.to_string()],
        _ => Vec::new(),
    }
}

/// What `hio serve` serves: the window, and programming the board under it.
struct BoardWindow<'a> {
    cli: &'a Cli,
    bus: &'a mut Bus,
    /// The map of the design on the board. Programming replaces it.
    map: RegisterMap,
    info: hns_host::hns2::Info,
    /// The PCIe card, with its config space from when it last answered.
    card: Option<hns_host::program::Card>,
    /// Host memory handed out to the client being served.
    pages: HostPages,
}

impl hns_host::hns2::Window for BoardWindow<'_> {
    fn info(&self) -> hns_host::hns2::Info {
        self.info.clone()
    }

    fn run(&mut self, batch: &Batch) -> Result<Reads, String> {
        refuse_steering(&self.map, batch)?;
        Ok(self.bus.run(batch)?)
    }

    fn program(
        &mut self,
        request: &hns_host::hns2::Program,
    ) -> Result<hns_host::hns2::Info, String> {
        self.reprogram(request)
    }

    fn hostmem(&mut self, request: &hns_host::hns2::Hostmem) -> Result<Vec<u8>, String> {
        use hns_host::hns2::HostmemOp;
        let (bundle, at) = (request.bundle, request.at);
        match request.op {
            HostmemOp::Attach => {
                let (size, addr) = self.pages.attach(self.cli, self.bus, &self.map, bundle)?;
                let mut answer = size.to_le_bytes().to_vec();
                answer.extend_from_slice(&addr.to_le_bytes());
                Ok(answer)
            }
            HostmemOp::Detach => self
                .pages
                .release(self.bus, &self.map, bundle)
                .map(|()| Vec::new()),
            HostmemOp::Read => {
                self.pages
                    .read(self.bus, &self.map, bundle, at, u64::from(request.len))
            }
            HostmemOp::Write => self
                .pages
                .write(self.bus, &self.map, bundle, at, request.data)
                .map(|()| Vec::new()),
        }
    }

    fn left(&mut self) -> Result<(), String> {
        self.pages.close(self.bus, &self.map)
    }
}

/// The registers that steer where the card reaches in host memory: the base
/// and the switch of each `host_mem` bundle, and the window of the DMA gate.
/// Answers each word's address and the register's name.
fn steering(map: &RegisterMap) -> Vec<(u32, &str)> {
    map.registers
        .iter()
        .filter(|r| {
            matches!(
                r.role.as_deref(),
                Some("host_base" | "host_on" | "dma_base" | "dma_size")
            )
        })
        .flat_map(|r| (0..r.words).map(move |w| ((r.offset + 4 * w) as u32, r.name.as_str())))
        .collect()
}

/// Refuses a batch from a `hio serve` client that writes a steering register.
///
/// The IOMMU passes the card's addresses through, so whoever writes these
/// points the card at any physical address, the kernel's memory included.
/// Only the server writes them, with a page it holds. A refused batch runs
/// none of its ops.
fn refuse_steering(map: &RegisterMap, batch: &Batch) -> Result<(), String> {
    let guarded = steering(map);
    if guarded.is_empty() {
        return Ok(());
    }
    for (frame, _) in batch.ops() {
        if !matches!(frame.op, hns_host::frame::Op::Write) {
            continue;
        }
        let Some((_, name)) = guarded.iter().find(|(addr, _)| *addr == frame.addr) else {
            continue;
        };
        let reg = map.get(name).ok();
        return Err(
            match (
                reg.and_then(|r| r.role.as_deref()),
                reg.and_then(|r| r.bundle.as_deref()),
            ) {
                (Some("host_base" | "host_on"), Some(bundle)) => format!(
                    "`{name}` points the card at host memory, so through `hio serve` only the \
                 server writes it. Nothing in this batch ran.\n\
                 Have the server hand the bundle a page: `hostmem attach {bundle}`."
                ),
                _ => format!(
                    "`{name}` sets where the card may reach in host memory, so through `hio serve` \
                 only the server writes it. Nothing in this batch ran.\n\
                 Have the server hand the gate a page: `hostmem attach dma`, or `--dma` on \
                 `load` and `memtest`."
                ),
            },
        );
    }
    Ok(())
}

/// Switches every `host_mem` bundle off and closes the DMA gate. `hio serve`
/// does this when it starts: a base left by an earlier run points at a page
/// that run has freed.
fn close_steering(bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
    let mut b = Batch::new();
    for r in &map.registers {
        match r.role.as_deref() {
            Some("host_on") | Some("dma_size") => write_wide(&mut b, map, &r.name, 0)?,
            _ => {}
        }
    }
    bus.run(&b)?;
    Ok(())
}

impl BoardWindow<'_> {
    /// Programs the board and takes the map sent with the bitstream, once the
    /// window answers with it.
    fn reprogram(
        &mut self,
        request: &hns_host::hns2::Program,
    ) -> Result<hns_host::hns2::Info, String> {
        let next = std::str::from_utf8(request.map)
            .map_err(|_| "the regs.json sent is not UTF-8".to_string())
            .and_then(|text| {
                RegisterMap::from_json(text)
                    .map_err(|e| format!("the regs.json sent cannot be read: {e}"))
            })?;
        if next.target != self.map.target {
            return Err(format!(
                "the regs.json sent is for {}, and this server serves {}.\n\
                 Pass the regs.json of a design built for this board.",
                next.target.as_deref().unwrap_or("no named target"),
                self.map.target.as_deref().unwrap_or("no named target"),
            ));
        }
        let bit = hns_host::bitstream::parse(request.bitstream).map_err(|e| e.to_string())?;
        let target = resolve_target(self.cli)?;
        let erase_wait = std::time::Duration::from_millis(u64::from(request.erase_wait_ms));
        // The new design starts with its bundles off; the pages of the old one
        // go first, in the same order as when a client leaves.
        self.pages.close(self.bus, &self.map)?;
        match &*self.bus {
            Bus::Pcie(_) => self.reprogram_pcie(&next, target.as_ref(), &bit, erase_wait)?,
            Bus::Jtag(_) => self.reprogram_jtag(
                &next,
                target.as_ref(),
                &bit,
                erase_wait,
                request.file(PS7_INIT_FILE),
            )?,
            Bus::Net(_) => unreachable!("`hio serve` opens a board, not a server"),
        }
        self.bus.check_identity_settled(&next)?;
        self.map = next;
        self.info.map_hash = Some(self.map.map_hash);
        Ok(self.info.clone())
    }

    /// Programs through the probe the window already holds, then selects the
    /// window again. The new design's window may be a different size, so the
    /// DR length follows the new map.
    ///
    /// Nothing about the PCIe side is checked, as with `hio program`: whether
    /// the machine also has the board as a card is the user's business.
    ///
    /// On a Zynq, the PS is set up from the `ps7_init.tcl` the client sent,
    /// through the DAP on the same probe.
    fn reprogram_jtag(
        &mut self,
        next: &RegisterMap,
        target: Option<&hns_targets::Target>,
        bit: &hns_host::bitstream::Bitstream,
        erase_wait: std::time::Duration,
        ps7_init: Option<&[u8]>,
    ) -> Result<(), String> {
        let ps7 = match ps7_init {
            _ if !uses_ps7(target) => None,
            Some(text) => {
                let text = std::str::from_utf8(text)
                    .map_err(|_| "the ps7_init.tcl sent is not UTF-8".to_string())?;
                let init = hns_host::ps7::Ps7Init::parse(text)
                    .map_err(|e| format!("the ps7_init.tcl sent: {e}"))?;
                let (dap_cfg, mem_ap) = dap_probe(self.cli)?;
                let Some(ap) = mem_ap else {
                    return Err(
                        "the PS must be set up, and the target's `dap` has no `mem_ap`.\n\
                         Add the access port of the system memory (`hio dap info` lists them)."
                            .to_string(),
                    );
                };
                Some((init, dap_cfg.chain, ap))
            }
            None if next
                .registers
                .iter()
                .any(|r| r.role.as_deref() == Some("calib")) =>
            {
                return Err(
                    "the new design reaches the PS's memory, so the PS must be set up after \
                     programming, and no ps7_init.tcl came with the bitstream. Nothing was \
                     programmed.\n\
                     `make` writes ps7_init.tcl beside the bitstream, and `hio --connect … \
                     program` sends it from there."
                        .to_string(),
                );
            }
            None => None,
        };
        let plan = config_plan(target, bit, false)?;
        let cfg = resolve_probe(self.cli)?;

        // From here the board no longer runs the map the server had.
        self.info.map_hash = None;
        let start = std::time::Instant::now();
        self.bus
            .program_jtag(&plan, cfg.ir_length, bit, erase_wait)?;
        sent(bit, start);

        // The DAP is on the same chain: pad the scans for it for a while.
        if let Some((init, chain, ap)) = &ps7 {
            let Bus::Jtag(bridge) = &mut *self.bus else {
                unreachable!("called for a JTAG window")
            };
            let m = bridge.io_mut();
            let fpga = m.chain();
            m.set_chain(*chain);
            let done = (|| {
                let mut cmds = Vec::new();
                hns_host::mpsse::push_tap_reset(&mut cmds);
                m.send(&cmds).map_err(|e| e.to_string())?;
                let mut dap = hns_host::adi::Dap::new(&mut *m);
                dap.power_up().map_err(|e| e.to_string())?;
                println!("setting the PS up from the ps7_init.tcl sent");
                ps7_run(&mut dap, *ap, init, true)
            })();
            m.set_chain(fpga);
            done?;
        }

        self.bus.reselect(&cfg, next, self.cli.update_gap)?;
        Ok(())
    }

    /// Programs over JTAG while the machine keeps the card, then writes the
    /// card's config space back, so the window answers at the same address.
    ///
    /// A design that looks different from the bus is refused before anything
    /// is programmed: the machine would have to enumerate the card again.
    fn reprogram_pcie(
        &mut self,
        next: &RegisterMap,
        target: Option<&hns_targets::Target>,
        bit: &hns_host::bitstream::Bitstream,
        erase_wait: std::time::Duration,
    ) -> Result<(), String> {
        // Everything that can refuse runs first, so a refusal leaves the
        // board and the server's map as they were.
        let plan = config_plan(target, bit, false)?;
        let cfg = resolve_probe(self.cli)?;
        let card = self.card.as_mut().expect("a PCIe window keeps its card");
        card.prepare(next)?;

        // From here the board no longer runs the map the server had.
        self.info.map_hash = None;
        drop(send_planned(&cfg, &plan, bit, erase_wait)?);
        Ok(card.restore()?)
    }
}

/// `program` through `hio serve`. The server programs the board, writes the
/// card's config space back, and takes this regs.json as its map.
fn program_remote(cli: &Cli, file: &std::path::Path, erase_wait_ms: u64) -> Result<(), String> {
    let addr = cli.connect.as_deref().expect("called with --connect");
    let (map_path, map) = find_regs(cli)?;
    let map_text = std::fs::read(&map_path).map_err(|e| format!("cannot read {map_path}: {e}"))?;
    let bytes = std::fs::read(file).map_err(|e| read_error(file, e))?;
    let bit = hns_host::bitstream::parse(&bytes).map_err(|e| e.to_string())?;
    println!("{}  {}  {} {}", bit.top(), bit.part, bit.date, bit.time);
    let erase_wait_ms = u32::try_from(erase_wait_ms)
        .map_err(|_| format!("--erase-wait-ms {erase_wait_ms} is too long"))?;

    let mut link = hns_host::hns2::Link::connect(addr).map_err(|e| e.to_string())?;
    let info = link.info();
    if info.kind == "sim" {
        return Err(format!(
            "the server at {addr} is a simulation, and it has no FPGA to program.\n\
             Generate the simulation again instead: `veryl harness gen --target sim`."
        ));
    }
    if info.target.is_some() && map.target.is_some() && info.target != map.target {
        return Err(format!(
            "the server at {addr} serves {}, and regs.json is for {}.\n\
             Pass the regs.json of a design built for that board.",
            info.target.as_deref().unwrap_or("a board"),
            map.target.as_deref().unwrap_or("another board"),
        ));
    }
    // The server names the files it uses from beside the bitstream (a
    // Zynq's PS setup), and decides whether a missing one matters.
    let beside = file.parent().unwrap_or(std::path::Path::new("."));
    for name in link.info().program_files.clone() {
        if !plain_file_name(&name) {
            return Err(format!(
                "the server at {addr} asks for a file named {name:?}, which is not a plain \
                 file name. Nothing was sent."
            ));
        }
        let path = beside.join(&name);
        if path.is_file() {
            let contents = std::fs::read(&path).map_err(|e| read_error(&path, e))?;
            link.send_file(&name, &contents)
                .map_err(|e| format!("the server at {addr} did not take {name}: {e}"))?;
            println!("sent {}", path.display());
        }
    }
    let start = std::time::Instant::now();
    link.program(erase_wait_ms, &map_text, &bytes)
        .map_err(|e| e.to_string())?;
    println!(
        "sent {} bytes; programmed in {:.2} s",
        bytes.len(),
        start.elapsed().as_secs_f64()
    );
    id(&mut Bus::Net(link), &map)
}

/// A name with no directory in it. A server names files for the client to
/// send, and must not reach anything but the ones beside the bitstream.
fn plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && std::path::Path::new(name).file_name() == Some(std::ffi::OsStr::new(name))
}

/// Sets the TCK gap between scans (`hns_host::mpsse::update_gap`).
///
/// The gap comes from the window clock. With a 50MHz window at Arty's default
/// TCK (15MHz), the bridge dropped back-to-back commands. A few extra cycles
/// between scans cost less than a slower TCK.
fn set_update_gap<C: hns_host::mpsse::Chan>(cli: &Cli, map: &RegisterMap, m: &mut Mpsse<C>) {
    let gap = cli
        .update_gap
        .unwrap_or_else(|| hns_host::bus::default_update_gap(m.tck(), map));
    m.set_update_gap(gap);
}

/// The card's BDF. Separate from opening the window because `check` looks at
/// the card (decode, bus mastering, IOMMU) before it opens the window.
fn find_bdf(cli: &Cli, pcie: &hns_regs::Pcie) -> Result<String, String> {
    Ok(hns_host::bus::pcie_bdf(cli.bdf.as_deref(), pcie)?)
}

/// Opens the window over the chosen transport. JTAG is the default: a PCIe
/// design has both, and JTAG is the one used to debug the other.
fn open_bus(cli: &Cli, map_path: &str, map: &RegisterMap) -> Result<Bus, String> {
    // A map generated for the simulator has only the socket.
    let sim = map.target.as_deref() == Some(hns_targets::SIM);
    let transport = if sim && cli.transport.is_none() && !cli.pcie {
        "sim"
    } else {
        cli.transport_name()
    };
    if let Some(addr) = &cli.connect {
        let link = hns_host::hns2::Link::connect(addr).map_err(|e| e.to_string())?;
        check_server(cli, &link, map, addr)?;
        return Ok(Bus::Net(link));
    }
    match transport {
        "sim" => {
            let dir = std::path::Path::new(map_path)
                .parent()
                .unwrap_or(std::path::Path::new("."));
            let link = hns_host::hns2::Link::open(dir).map_err(|e| e.to_string())?;
            check_server(cli, &link, map, hns_host::hns2::ADDR_FILE)?;
            Ok(Bus::Net(link))
        }
        "jtag" => Ok(Bus::jtag(&resolve_probe(cli)?, map, cli.update_gap)?),
        "pcie" => Ok(Bus::pcie(cli.bdf.as_deref(), map)?),
        other => Err(format!(
            "`--transport {other}` is not a transport this tool has; use `jtag`, `pcie` or `sim`."
        )),
    }
}

/// The lines of `check`. There are only three marks (`ok` / `NG` / `--`), so
/// the failures and their fixes stand out.
#[derive(Default)]
struct Checks {
    bad: usize,
}

impl Checks {
    fn ok(&self, what: &str, value: impl std::fmt::Display) {
        println!("ok  {what:<7} {value}");
    }

    /// A failed item. The fix follows on indented lines.
    fn ng(&mut self, what: &str, value: impl std::fmt::Display, fix: &str) {
        self.bad += 1;
        println!("NG  {what:<7} {value}");
        for line in fix.lines().filter(|l| !l.trim().is_empty()) {
            println!("            {}", line.trim_start());
        }
    }

    /// Prints an error as a failed item. It relies on this tool's error shape:
    /// the first line says what is wrong, the rest says how to fix it.
    fn ng_err(&mut self, what: &str, err: &str) {
        let (head, rest) = err.split_once('\n').unwrap_or((err, ""));
        self.ng(what, head, rest);
    }

    /// An item that could not be tried because an earlier one failed. It is
    /// printed, because "not tried" is not the same as "not there".
    fn skip(&self, what: &str, why: &str) {
        println!("--  {what:<7} {why}");
    }

    fn finish(&self) -> Result<(), String> {
        if self.bad == 0 {
            println!("ready");
            Ok(())
        } else {
            Err(format!(
                "{} check(s) failed; the fixes are under each NG line.",
                self.bad
            ))
        }
    }
}

/// Formats a size the way `--size` spells it (`64M`, `2M`, `4k`), so it can
/// be pasted back.
fn size_str(bytes: u64) -> String {
    for (unit, shift) in [("G", 30), ("M", 20), ("k", 10)] {
        if bytes >= 1 << shift && bytes.is_multiple_of(1 << shift) {
            return format!("{}{unit}", bytes >> shift);
        }
    }
    bytes.to_string()
}

/// Checks that everything this design needs is ready. Nothing is written.
///
/// One line per item, with a fix for each failure. An item that cannot be
/// tried because an earlier one failed gets `--` and a reason (for example,
/// the window cannot open while decode is off). It checks:
///
/// - always: the map, the window (magic, hash, `timeouts`), `dram` calibration
/// - over PCIe: the card, the BAR, decode, the link
/// - with a DMA engine: bus mastering, the IOMMU, huge pages, whether the DMA
///   engine is idle, and whether an address for the card can be taken
///
/// The point is to show at once what a reboot or reprogramming turns off
/// (decode, bus mastering, IOMMU, huge pages).
fn check(cli: &Cli, map_path: &str, map: &RegisterMap) -> Result<(), String> {
    use hns_host::{dma, pcie};

    let mut c = Checks::default();
    c.ok("map", format!("{map_path} (hash {:#010x})", map.map_hash));

    let pcie_run = cli.transport_name() == "pcie";
    // The card's DMA engine, driven by the host (`dma_*`, with `dram`) or by
    // the DUT (`host_mem`). Both need the same from this machine.
    let gate = map.get("dma_base").is_ok();
    let apertures: Vec<(String, u64)> = map
        .registers
        .iter()
        .filter(|r| r.role.as_deref() == Some("host_aperture"))
        .filter_map(|r| Some((r.bundle.clone()?, r.value?)))
        .collect();
    let requester = pcie_run && (gate || !apertures.is_empty());
    // Whether to open the window. Do not open it when it is known to fail,
    // or a second error hides the first.
    let mut window = true;
    // Whether to try taking an address for the card (IOMMU and huge pages ready).
    let mut handover = requester;
    let mut bdf = None;

    if pcie_run {
        let Some(card) = &map.pcie else {
            c.ng(
                "card",
                "this map has no PCIe endpoint",
                "Generate with `--transport pcie` and re-synthesize, or drop `-p` here.",
            );
            return c.finish();
        };
        let found = match find_bdf(cli, card) {
            Ok(found) => found,
            Err(why) => {
                c.ng_err("card", &why);
                return c.finish();
            }
        };
        c.ok("card", &found);

        let root = std::path::Path::new(pcie::SYSFS);
        match pcie::info_at(root, &found) {
            Ok(info) => {
                if info.bar0_reg == Some(0) && info.bar0_start != 0 {
                    let why = pcie::Error::NotDecoding {
                        bdf: found.clone(),
                        assigned: info.bar0_start,
                    };
                    c.ng_err("bar", &why.to_string());
                    window = false;
                } else if info.bar0_bytes != u64::from(card.bar_bytes) {
                    c.ng(
                        "bar",
                        format!(
                            "{} on the card, {} in the map",
                            size_str(info.bar0_bytes),
                            size_str(u64::from(card.bar_bytes))
                        ),
                        "The card runs another bitstream: `hio program` the one beside the map.",
                    );
                    window = false;
                } else {
                    c.ok("bar", size_str(info.bar0_bytes));
                }
                // Another bitstream, or one from a generator that wrote the
                // class code in a form the PCIE3 IP ignores.
                match (card.class_code, info.class) {
                    (Some(want), Some(got)) if want != got => c.ng(
                        "class",
                        format!("{got:#08x} on the card, {want:#08x} in the map"),
                        "The card runs another bitstream, or one generated before the class code \
                         reached the PCIE3 IP. Generate again and re-synthesize.",
                    ),
                    (Some(_), Some(got)) => c.ok("class", format!("{got:#08x}")),
                    _ => {}
                }
                // With a `host_irq` bundle the card must have INTA, or the
                // driver gets no interrupt (a probe can fail with -22).
                if map
                    .registers
                    .iter()
                    .any(|r| r.role.as_deref() == Some("irq_level"))
                {
                    match (info.interrupt_pin, info.irq) {
                        (Some(0), _) => c.ng(
                            "irq",
                            "the card has no interrupt pin",
                            "The card runs a bitstream built without host_irq. Program the one \
                             this map was generated with.",
                        ),
                        (Some(_), Some(0) | None) => c.ok("irq", "INTA, no IRQ assigned yet"),
                        (Some(_), Some(irq)) => c.ok("irq", format!("INTA, IRQ {irq}")),
                        (None, _) => {}
                    }
                }
                if info.enabled {
                    c.ok("decode", "on");
                } else {
                    c.ng(
                        "decode",
                        "off",
                        &format!("echo 1 | sudo tee /sys/bus/pci/devices/{found}/enable"),
                    );
                    window = false;
                }
            }
            Err(why) => {
                c.ng_err("bar", &why.to_string());
                window = false;
            }
        }
        // A narrow link is not a failure, only slow. Show it next to the maximum.
        if let Some(link) = pcie::link_at(root, &found) {
            let mut value = format!("{} x{}", link.speed, link.width);
            if link.width < link.max_width || link.speed != link.max_speed {
                value += &format!(" (the card allows {} x{})", link.max_speed, link.max_width);
            }
            c.ok("link", value);
        }

        if requester {
            match dma::bus_master(&found) {
                Ok(true) => c.ok("master", "on"),
                // Off after a reboot. `hio -p` turns it on when it hands the
                // card host memory, so this is not a failure.
                Ok(false) => {
                    c.ok(
                        "master",
                        "off; hio turns it on when it hands the card host memory",
                    );
                    handover = false;
                }
                Err(why) => {
                    c.ng_err("master", &why.to_string());
                    handover = false;
                }
            }
            match dma::iommu(&found) {
                Ok(dma::Iommu::Absent) => c.ok("iommu", "nothing translates for this card"),
                Ok(dma::Iommu::Identity { group }) => {
                    c.ok("iommu", format!("identity (group {group})"))
                }
                Ok(dma::Iommu::Translating { group, kind }) => {
                    c.ng(
                        "iommu",
                        format!("{kind} (group {group})"),
                        &format!("echo identity | sudo tee /sys/kernel/iommu_groups/{group}/type"),
                    );
                    handover = false;
                }
                Err(why) => {
                    c.ng_err("iommu", &why.to_string());
                    handover = false;
                }
            }
            let too_small = |pages: &dma::Hugepages| {
                apertures
                    .iter()
                    .find(|(_, bytes)| *bytes > pages.size_bytes)
                    .cloned()
            };
            match dma::hugepages() {
                Ok(pages) if let Some((bundle, bytes)) = too_small(&pages) => {
                    c.ng(
                        "pages",
                        format!(
                            "{} each, and `{bundle}` reaches {}",
                            size_str(pages.size_bytes),
                            size_str(bytes)
                        ),
                        &format!(
                            "make `aperture` at most {} in Harness.toml and generate again",
                            size_str(pages.size_bytes)
                        ),
                    );
                    handover = false;
                }
                Ok(pages) if pages.free > 0 => c.ok(
                    "pages",
                    format!(
                        "{} of {} free ({} each)",
                        pages.free,
                        pages.total,
                        size_str(pages.size_bytes)
                    ),
                ),
                Ok(pages) => {
                    c.ng(
                        "pages",
                        format!("{} of {} free", pages.free, pages.total),
                        "sudo sysctl -w vm.nr_hugepages=64",
                    );
                    handover = false;
                }
                Err(why) => {
                    c.ng_err("pages", &why.to_string());
                    handover = false;
                }
            }
        }
        bdf = Some(found);
    }

    // From here on, read through the window.
    let calib: Vec<&hns_regs::Register> = map
        .registers
        .iter()
        .filter(|r| r.role.as_deref() == Some("calib"))
        .collect();
    let mut bus = None;
    if !window {
        c.skip(
            "window",
            "cannot be opened until the NG lines above are fixed",
        );
    } else {
        match open_bus(cli, map_path, map) {
            Ok(opened) => bus = Some(opened),
            Err(why) => c.ng_err("window", &why),
        }
    }
    if let Some(bus) = &mut bus {
        match bus
            .identity(map)
            .and_then(|(m, h)| hns_host::bus::check_identity(m, h, map))
            .map_err(String::from)
        {
            Err(why) => c.ng_err("window", &why),
            Ok(()) => {
                let timeouts = if map.get("harness_timeout").is_ok() {
                    rd(bus, offset_of(map, "harness_timeout")?)?
                } else {
                    0
                };
                if timeouts == 0 {
                    c.ok("window", "magic and map hash match, no timeouts");
                } else {
                    c.ng(
                        "window",
                        format!("the window answered on its own {timeouts} time(s)"),
                        "A terminator did not answer in time, so the window returned 0. \
                         Read it with `hio id`, then clear it: hio write harness_timeout 1",
                    );
                }
                for r in &calib {
                    let name = r.bundle.as_deref().unwrap_or(&r.name);
                    if rd(bus, r.offset as u32)? & 1 == 1 {
                        c.ok("memory", format!("{name} calibrated"));
                    } else {
                        c.ng(
                            "memory",
                            format!("{name} not calibrated"),
                            "The controller calibrates for tens of ms after configuration. \
                             If it stays 0, check the memory clock and the board reset.",
                        );
                    }
                }
                // Report a DUT still held by `--hold`. The window answers as
                // usual, so a forgotten release is otherwise invisible.
                if let Ok(state) = map.get("dut_reset_state")
                    && rd(bus, state.offset as u32)? & 1 == 1
                {
                    c.ok("dut", "held in reset (hio reset --release)");
                }
                if let (true, true, Some(found)) = (requester, gate, &bdf) {
                    match require_idle(bus, map, found) {
                        Ok(()) => c.ok("engine", "idle"),
                        Err(why) => c.ng_err("engine", &why),
                    }
                }
            }
        }
    } else {
        if !calib.is_empty() {
            c.skip("memory", "needs the window");
        }
        if requester && gate {
            c.skip("engine", "needs the window");
        }
    }

    // Last, take a real page: does pagemap give a physical address (needs root)?
    if let (true, Some(found)) = (requester, &bdf) {
        if !handover {
            c.skip(
                "address",
                "needs bus mastering, the IOMMU and huge pages above",
            );
        } else {
            match dma::Buffer::huge(found) {
                Ok(buf) => c.ok(
                    "address",
                    format!("{:#x} ({})", buf.bus_addr(), size_str(buf.len() as u64)),
                ),
                Err(why) => c.ng_err("address", &why.to_string()),
            }
        }
    }
    c.finish()
}

#[allow(clippy::too_many_arguments)]
/// The arguments of `dma-fire`, grouped so the call stays readable.
struct DmaFireArgs {
    at: u64,
    len: u64,
    seed: u32,
    expect_fault: bool,
    mps: Option<u32>,
    to_card: bool,
    pcie_addr: Option<u64>,
}

/// Where `dma-fire` points the card.
enum Dest {
    /// A huge page on this machine, which hio fills or checks.
    Page(hns_host::dma::Buffer),
    /// A bus address given with `--pcie-addr`, for `len` bytes.
    Addr { addr: u64, len: u64 },
}

impl Dest {
    fn bus_addr(&self) -> u64 {
        match self {
            Dest::Page(buffer) => buffer.bus_addr(),
            Dest::Addr { addr, .. } => *addr,
        }
    }

    fn len(&self) -> u64 {
        match self {
            Dest::Page(buffer) => buffer.len() as u64,
            Dest::Addr { len, .. } => *len,
        }
    }
}

/// Fires one descriptor.
///
/// This is the harness's own DMA engine, not the DUT's. By default it reads
/// the memory the DUT shares and writes one huge page on this machine.
///
/// The source gets a pattern first. Otherwise a page of zeros cannot tell
/// "arrived" from "nothing happened".
fn dma_fire(
    bus: &mut Bus,
    map: &RegisterMap,
    cli: &Cli,
    bundle: Option<&str>,
    args: DmaFireArgs,
) -> Result<(), String> {
    use hns_host::dma;

    let DmaFireArgs {
        at,
        len,
        seed,
        expect_fault,
        mps,
        to_card,
        pcie_addr,
    } = args;

    require_requester(map)?;
    let Some(pcie) = &map.pcie else {
        return Err(
            "regs.json has no `pcie` section, so there is no card to hand memory to.".to_string(),
        );
    };

    let bundle = match bundle {
        Some(name) => name.to_string(),
        None => {
            let memories: Vec<&str> = map
                .regions
                .iter()
                .filter(|r| r.kind.as_deref() == Some("memory"))
                .map(|r| r.name.as_str())
                .collect();
            match memories.as_slice() {
                [only] => (*only).to_string(),
                [] => return Err("this design has no memory region to read from.".to_string()),
                many => {
                    return Err(format!(
                        "say which memory to read from: {}",
                        many.join(", ")
                    ));
                }
            }
        }
    };
    let port = mem_port(map, &bundle)?;
    let entry_bytes = port.entry_bytes();
    let words_per_entry = port.words();
    if !at.is_multiple_of(entry_bytes as u64) || !len.is_multiple_of(entry_bytes as u64) {
        return Err(format!(
            "`{bundle}` holds {entry_bytes} bytes per entry.\n\
             --at and --len must both be multiples of {entry_bytes}."
        ));
    }
    if len == 0 {
        return Err(
            "--len 0 moves nothing; the gate refuses a zero-length descriptor.".to_string(),
        );
    }
    // The length must fit the length field. Extra bits are silently dropped,
    // the gate sees length 0, and its error would not show the real reason.
    let len_bits = map.get("dma_len").map(|r| r.width).unwrap_or(20);
    let most = (1u64 << len_bits) - 1;
    if len > most {
        return Err(format!(
            "{len} bytes does not fit one descriptor: its length field is {len_bits} bits, \
             so the maximum is {most} bytes.\nFire several, or ask for at most \
             {} bytes at a time.",
            most - most % entry_bytes as u64
        ));
    }
    let from = at as usize / entry_bytes;
    let entries = len as usize / entry_bytes;
    if from + entries > port.depth() {
        return Err(format!(
            "0x{at:x} + {len} bytes runs past `{bundle}`, which holds {} bytes.",
            port.depth() * entry_bytes
        ));
    }

    // The host page. With --expect-fault the card cannot reach it; its address
    // is taken only to compare with the fault address.
    let bdf = find_bdf(cli, pcie)?;
    let mut dest = match pcie_addr {
        Some(addr) => {
            if !addr.is_multiple_of(4) {
                return Err(format!(
                    "--pcie-addr 0x{addr:x} is not a multiple of 4. The engine moves whole words."
                ));
            }
            // Under translation the address would not be the one the card
            // reaches, and the RAM check below would mean nothing.
            dma::require_untranslated(&bdf).map_err(|e| e.to_string())?;
            dma::require_bus_master(&bdf).map_err(|e| e.to_string())?;
            dma::require_not_ram(addr, len).map_err(|e| e.to_string())?;
            Dest::Addr { addr, len }
        }
        None if expect_fault => {
            Dest::Page(dma::Buffer::huge_while_translating(&bdf).map_err(|e| e.to_string())?)
        }
        None => Dest::Page(dma::Buffer::huge(&bdf).map_err(|e| e.to_string())?),
    };
    if len > dest.len() {
        return Err(format!(
            "{len} bytes does not fit the page this machine hands out ({} bytes).",
            dest.len()
        ));
    }
    println!("card     {bdf}");
    match &dest {
        Dest::Page(buffer) => println!(
            "page     0x{:x} for {} bytes",
            buffer.bus_addr(),
            buffer.len()
        ),
        Dest::Addr { addr, len } => println!("address  0x{addr:x} for {len} bytes (--pcie-addr)"),
    }

    // Poison the destination before firing. Unwritten words keep the poison,
    // so "not arrived" and "wrong data" look different. The pattern goes to
    // the source; which side is which depends on the direction.
    const POISON_WORD: u32 = u32::from_le_bytes([POISON; 4]);
    if let Dest::Page(buffer) = &mut dest
        && to_card
    {
        for e in 0..entries {
            for w in 0..words_per_entry {
                let byte = (e * words_per_entry + w) * 4;
                if byte + 4 > len as usize {
                    break;
                }
                let word = pattern(seed, from + e, w).to_le_bytes();
                buffer.as_mut_slice()[byte..byte + 4].copy_from_slice(&word);
            }
        }
    } else if let Dest::Page(buffer) = &mut dest {
        buffer.as_mut_slice()[..len as usize].fill(POISON);
    }

    // Write the memory side, with the same seed and formula as `memtest`.
    for (a, b_end) in entry_groups(&port, from, from + entries) {
        let mut b = mem_batch(&port);
        set_mem_page(&mut b, map, &port, a, bus.master())?;
        if let MemPort::Indirect { maddr, .. } = &port {
            b.write(maddr.offset as u32, a as u32);
        }
        for e in a..b_end {
            for w in 0..words_per_entry {
                let value = if to_card {
                    POISON_WORD
                } else {
                    pattern(seed, e, w)
                };
                b.write(word_at(&port, e, w), value);
            }
        }
        bus.run(&b)?;
    }

    require_idle(bus, map, &bdf)?;

    // One descriptor: the page and sizes first, `go` last. A batch runs in
    // order, so one round trip is enough.
    let before = dma_counters(bus, map)?;
    let lost_before = Losses::read(bus, map)?;
    let mut b = Batch::new();
    // Write the limits every time. Keeping the last run's limit would run the
    // same command with a different TLP size.
    write_wide(&mut b, map, "dma_mps_limit", mps_limit(mps)?)?;
    write_wide(&mut b, map, "dma_mrrs_limit", mps_limit(mps)?)?;
    write_wide(&mut b, map, "dma_dir", u64::from(to_card))?;
    // The gate lets the card reach only this range.
    write_wide(&mut b, map, "dma_base", dest.bus_addr())?;
    write_wide(&mut b, map, "dma_size", dest.len())?;
    write_wide(&mut b, map, "dma_pcie_addr", dest.bus_addr())?;
    write_wide(&mut b, map, "dma_axi_addr", at)?;
    write_wide(&mut b, map, "dma_len", len)?;
    write_wide(&mut b, map, "dma_go", 1)?;
    let started = std::time::Instant::now();
    bus.run(&b)?;

    // `busy` falling means "all sent", not "all arrived". MemWr is posted, so
    // only the data shows arrival. The time step is one window round trip
    // (about 1.2us), so transfers under tens of us are not measured well.
    let deadline = started + std::time::Duration::from_secs(2);
    let mut busy = 1;
    while std::time::Instant::now() < deadline {
        busy = rd(bus, offset_of(map, "dma_busy")?)?;
        if busy == 0 {
            break;
        }
    }
    let took = started.elapsed();
    let after = dma_counters(bus, map)?;
    println!(
        "gate     done {} (+{})  out-of-range {} (+{})  while-busy {} (+{})  error {}",
        after.done,
        after.done.wrapping_sub(before.done),
        after.out_of_range,
        after.out_of_range.wrapping_sub(before.out_of_range),
        after.while_busy,
        after.while_busy.wrapping_sub(before.while_busy),
        after.error,
    );
    if let (Some(before), Some(now)) = (lost_before, Losses::read(bus, map)?) {
        for line in now.since(&before) {
            println!("lost     {line}");
        }
    }
    // Bytes per TLP, which mostly sets the speed. Read it after firing: the
    // limit is written just before, so an earlier read shows the last run.
    // Reads and writes are negotiated apart, so they use different registers.
    if to_card {
        println!(
            "request  {} bytes per read TLP",
            tlp_bytes(bus, map, "dma_mrrs")?
        );
    } else {
        println!("payload  {} bytes per TLP", tlp_bytes(bus, map, "dma_mps")?);
    }
    // Speed is why this path exists, so always print it (reading through the
    // window gives 3.06 MB/s).
    println!(
        "moved    {len} bytes in {:.0} us ({:.1} MB/s)",
        took.as_secs_f64() * 1e6,
        len as f64 / took.as_secs_f64() / 1e6,
    );
    if busy != 0 {
        return Err(
            "the engine is still busy after 2 seconds: the descriptor went in but \
             nothing came back.\nCheck that the memory answers (`hio read` the region) \
             and that the link is up."
                .to_string(),
        );
    }
    if after.out_of_range != before.out_of_range {
        return Err(format!(
            "the gate refused the descriptor: 0x{:x} + {len} bytes is not inside the range \
             it was given (0x{:x} for {} bytes).",
            dest.bus_addr(),
            dest.bus_addr(),
            dest.len()
        ));
    }

    if expect_fault {
        println!(
            "\nfired with the IOMMU still translating. The card should have been refused. \
             Look for the address it put on the bus:\n\
             \x20   sudo dmesg | tail\n\
             \x20   DMAR: [DMA {}] Request device [{bdf}] fault addr 0x{:x}\n\n\
             If that address matches the one above, the TLP header is right. Only then \
             pass the card through:\n\
             \x20   echo identity | sudo tee /sys/kernel/iommu_groups/<n>/type",
            if to_card { "Read" } else { "Write" },
            dest.bus_addr()
        );
        return Ok(());
    }
    if matches!(dest, Dest::Addr { .. }) && !to_card {
        println!(
            "landed   not checked: hio cannot read 0x{:x}. Read it from the other side.",
            dest.bus_addr()
        );
        return Ok(());
    }

    // Compare what landed, on the destination side. Toward the card, the
    // memory is read back through the window, which is slow for large sizes.
    let landed: Vec<u32> = if to_card {
        let mut got = Vec::with_capacity(entries * words_per_entry);
        for (a, b_end) in entry_groups(&port, from, from + entries) {
            let mut b = mem_batch(&port);
            set_mem_page(&mut b, map, &port, a, bus.master())?;
            if let MemPort::Indirect { maddr, .. } = &port {
                b.write(maddr.offset as u32, a as u32);
            }
            let mut hs = Vec::with_capacity((b_end - a) * words_per_entry);
            for e in a..b_end {
                for w in 0..words_per_entry {
                    hs.push(b.read(word_at(&port, e, w)));
                }
            }
            let values = bus.run(&b)?;
            got.extend(hs.into_iter().map(|h| values[h]));
        }
        got
    } else if let Dest::Page(buffer) = &dest {
        let got = buffer.as_slice();
        let (words, _) = got.as_chunks::<4>();
        words.iter().map(|w| u32::from_le_bytes(*w)).collect()
    } else {
        unreachable!("an address that is not hio's is returned above when not --to-card")
    };

    // From an address that is not hio's there is nothing to compare with.
    // Show what came back, and whether every word was written.
    if let Dest::Addr { addr, .. } = dest {
        let words = len as usize / 4;
        let untouched = landed
            .iter()
            .take(words)
            .filter(|&&word| word == POISON_WORD)
            .count();
        let first: Vec<String> = landed
            .iter()
            .take(words.min(8))
            .map(|word| format!("{word:08x}"))
            .collect();
        println!("read     {}", first.join(" "));
        if untouched == 0 {
            println!("landed   {len} bytes from 0x{addr:x} in the memory");
            return Ok(());
        }
        return Err(format!(
            "{untouched} of {words} words in the memory still hold the poison \
             (0x{POISON_WORD:08x}): no completion wrote them, or 0x{addr:x} holds that value."
        ));
    }

    let words = len as usize / 4;
    let expect = |index: usize| {
        pattern(
            seed,
            from + index / words_per_entry,
            index % words_per_entry,
        )
    };

    // Say what arrived, not only where it differs. The kind of damage (shifted,
    // doubled, not written) shows only once we know which address a wrong
    // value came from.
    const SHOW: usize = 12;
    let mut bad = 0usize;
    let mut lines: Vec<String> = Vec::new();
    let mut deltas: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (index, &have) in landed.iter().enumerate().take(words) {
        let want = expect(index);
        if have == want {
            continue;
        }
        bad += 1;
        match runs.last_mut() {
            Some(run) if run.1 == index * 4 => run.1 = index * 4 + 4,
            _ => runs.push((index * 4, index * 4 + 4)),
        }
        // Which address the value came from. Search only nearby; a far match
        // is chance.
        let near = (index.saturating_sub(4096))..(index + 4096).min(words);
        let source = near.clone().find(|&i| i != index && expect(i) == have);
        if let Some(src) = source {
            *deltas.entry((src as i64 - index as i64) * 4).or_default() += 1;
        }
        if lines.len() < SHOW {
            let what = match source {
                Some(src) => format!(
                    "the word from byte {} ({:+} bytes)",
                    src * 4,
                    (src as i64 - index as i64) * 4
                ),
                None if have == u32::from_le_bytes([POISON; 4]) => {
                    "still the poison, so nothing was written there".to_string()
                }
                None => "not a word of this pattern at all".to_string(),
            };
            lines.push(format!(
                "  byte {:>7}: wanted 0x{want:08x}, found 0x{have:08x} -- {what}",
                index * 4
            ));
        }
    }
    if bad == 0 {
        if to_card {
            println!("landed   {len} bytes in the memory matched what the host page held");
        } else {
            println!("landed   {len} bytes matched what the memory holds");
        }
        return Ok(());
    }

    let mut report = format!("{bad} of {words} words differ.\n{}", lines.join("\n"));
    if bad > lines.len() {
        report.push_str(&format!("\n  ... and {} more", bad - lines.len()));
    }
    // Print the bad ranges. The first address and a count cannot tell "bad
    // from here on" from "bad, then good again", and that tells where it fails.
    if !runs.is_empty() {
        let shown: Vec<String> = runs
            .iter()
            .take(8)
            .map(|&(a, b)| format!("{a}..{b} ({} bytes)", b - a))
            .collect();
        report.push_str(&format!("\nbad runs: {}", shown.join(", ")));
        if runs.len() > shown.len() {
            report.push_str(&format!(" ... and {} more", runs.len() - shown.len()));
        }
    }
    // The spread of offsets shows the shape. One dominant offset means one
    // lost beat.
    if !deltas.is_empty() {
        let mut by_count: Vec<_> = deltas.into_iter().collect();
        by_count.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let top: Vec<String> = by_count
            .iter()
            .take(4)
            .map(|(d, n)| format!("{d:+} bytes x{n}"))
            .collect();
        report.push_str(&format!("\nwhere it came from: {}", top.join(", ")));
    }
    Err(report)
}

/// Turns `--mps` into the register value. 0 means no limit.
fn mps_limit(bytes: Option<u32>) -> Result<u64, String> {
    let Some(bytes) = bytes else {
        return Ok(0);
    };
    // PCIe encodes only six sizes, doubling from 128 to 4096.
    let code = (0..6).find(|code| 128u32 << code == bytes).ok_or_else(|| {
        format!("{bytes} is not a TLP payload size. Use one of 128, 256, 512, 1024, 2048, 4096.")
    })?;
    Ok(code as u64 + 1)
}

/// Bytes per TLP the DMA engine uses now.
///
/// The register holds a code: 0 is 128 bytes, and each step doubles, up to
/// PCIe's 4096. Writes (`dma_mps`) and reads (`dma_mrrs`) are negotiated
/// apart, so the caller names the register.
fn tlp_bytes(bus: &mut Bus, map: &RegisterMap, register: &str) -> Result<u32, String> {
    let code = rd(bus, offset_of(map, register)?)?;
    Ok(128 << code.min(5))
}

/// The error for `--dma` when the window is not reached over PCIe.
fn not_over_pcie(transport: &str, command: &str) -> String {
    format!(
        "the card moves data over PCIe, and this is {transport}.\n\
         Reach the window over PCIe too:\n\n    \
         sudo \"$(command -v hio)\" -p {command} <bundle> ..."
    )
}

/// Checks that the design has a requester, before the window is opened.
/// Otherwise the error would be about the probe. Only a PCIe design with a
/// `dram` bundle has `dma_*`: the borrowed DMA engine reads 256 bits at a
/// time, and only the memory controller bus carries that width.
fn require_requester(map: &RegisterMap) -> Result<(), String> {
    if map.get("dma_base").is_ok() {
        return Ok(());
    }
    Err(
        "this design has no requester: regs.json has no `dma_*` registers.\n\
         They exist only in a design generated with `--transport pcie` whose memory is a \
         `dram` bundle."
            .to_string(),
    )
}

/// The pages handed to `host_mem` bundles, held for a procedure file or the
/// prompt.
///
/// The card writes host memory with the IOMMU passing its addresses through,
/// so nothing but the order here keeps it off a freed page: a bundle is
/// switched off, and its last command allowed to finish, before its page goes.
///
/// Through `hio serve`, the page is in the server's memory and the server
/// holds it; only the bundle name is kept here, to give it back.
#[derive(Default)]
struct HostPages {
    held: Vec<(String, hns_host::dma::Buffer)>,
    /// Pages the server holds: the name and the page size.
    remote: Vec<(String, u64)>,
}

/// The name under which `hostmem` hands a page to the DMA gate instead of a
/// `host_mem` bundle: the prefix of the gate's registers.
const GATE: &str = "dma";

/// What a page is handed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// A `host_mem` bundle, which reaches this many bytes.
    Bundle(u64),
    /// The DMA gate: the host fires descriptors into the page.
    Gate,
}

/// What `name` hands a page to.
fn holder(map: &RegisterMap, name: &str) -> Result<Holder, String> {
    if name == GATE
        && map
            .registers
            .iter()
            .any(|r| r.role.as_deref() == Some("dma_base"))
    {
        return Ok(Holder::Gate);
    }
    host_aperture(map, name).map(Holder::Bundle)
}

/// How long `close` waits for a command that started before `_on` went to 0.
/// One 4 KB page takes microseconds; a DUT that stopped taking beats never
/// finishes.
const HOST_MEM_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

impl HostPages {
    fn page(&mut self, bundle: &str) -> Result<&mut hns_host::dma::Buffer, String> {
        self.held
            .iter_mut()
            .find(|(name, _)| name == bundle)
            .map(|(_, page)| page)
            .ok_or_else(|| no_page(bundle))
    }

    fn has(&self, bundle: &str) -> bool {
        self.held.iter().any(|(name, _)| name == bundle)
            || self.remote.iter().any(|(name, _)| name == bundle)
    }

    /// The size of a page the server holds.
    fn served(&self, bundle: &str) -> Result<u64, String> {
        self.remote
            .iter()
            .find(|(name, _)| name == bundle)
            .map(|(_, size)| *size)
            .ok_or_else(|| no_page(bundle))
    }

    /// Switches one bundle off, waits for it, and frees its page.
    fn release(&mut self, bus: &mut Bus, map: &RegisterMap, bundle: &str) -> Result<(), String> {
        if let Bus::Net(link) = bus {
            let at = self
                .remote
                .iter()
                .position(|(name, _)| name == bundle)
                .ok_or_else(|| format!("`{bundle}` has no host memory to give back."))?;
            link.hostmem_detach(bundle).map_err(|e| e.to_string())?;
            self.remote.remove(at);
            return Ok(());
        }
        let at = self
            .held
            .iter()
            .position(|(name, _)| name == bundle)
            .ok_or_else(|| format!("`{bundle}` has no host memory to give back."))?;
        // Closed first, then wait for what was already taken.
        let (off, busy) = match holder(map, bundle)? {
            Holder::Gate => ("dma_size".to_string(), "dma_busy".to_string()),
            Holder::Bundle(_) => (format!("{bundle}_on"), format!("{bundle}_busy")),
        };
        let mut b = Batch::new();
        write_wide(&mut b, map, &off, 0)?;
        bus.run(&b)?;
        let start = std::time::Instant::now();
        while read_reg(bus, map, &busy)?[0] != 0 {
            if start.elapsed() > HOST_MEM_SETTLE {
                // Keep the page: the command may still write it. It goes when
                // hio exits, which is the best left to do.
                return Err(format!(
                    "`{bundle}` is switched off, but a command it took earlier has not \
                     finished, so its page is kept until hio exits.\n\
                     The DUT probably stopped taking or giving beats. Reset it \
                     (`hio reset`) before hio exits."
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.held.remove(at);
        Ok(())
    }

    /// Gives every page back. Called however the procedure or the prompt
    /// ended.
    fn close(&mut self, bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
        let bundles: Vec<String> = self
            .held
            .iter()
            .map(|(name, _)| name.clone())
            .chain(self.remote.iter().map(|(name, _)| name.clone()))
            .collect();
        let mut first = Ok(());
        for bundle in bundles {
            let done = self.release(bus, map, &bundle);
            if first.is_ok() {
                first = done;
            }
        }
        first
    }

    /// Hands `bundle` a page and switches it on. Answers the page size and
    /// its bus address.
    fn attach(
        &mut self,
        cli: &Cli,
        bus: &mut Bus,
        map: &RegisterMap,
        bundle: &str,
    ) -> Result<(u64, u64), String> {
        let to = holder(map, bundle)?;
        if self.has(bundle) {
            return Err(format!("`{bundle}` already has host memory."));
        }
        let pcie = match bus {
            Bus::Pcie(_) => {
                let Some(pcie) = &map.pcie else {
                    return Err("regs.json has no `pcie` section, so there is no card.".to_string());
                };
                pcie
            }
            Bus::Jtag(_) => return Err(not_over_pcie("jtag", "run")),
            Bus::Net(link) => {
                let (size, addr) = link.hostmem_attach(bundle).map_err(|e| e.to_string())?;
                self.remote.push((bundle.to_string(), size));
                return Ok((size, addr));
            }
        };
        let bdf = find_bdf(cli, pcie)?;
        let_card_master(&bdf)?;
        let page = hns_host::dma::Buffer::huge(&bdf).map_err(|e| e.to_string())?;
        let aperture = match to {
            Holder::Bundle(aperture) => aperture,
            Holder::Gate => {
                // The gate refuses a descriptor outside the page, so nothing
                // is checked against a size here.
                let mut b = Batch::new();
                write_wide(&mut b, map, "dma_base", page.bus_addr())?;
                write_wide(&mut b, map, "dma_size", page.len() as u64)?;
                bus.run(&b)?;
                let answer = (page.len() as u64, page.bus_addr());
                self.held.push((bundle.to_string(), page));
                return Ok(answer);
            }
        };
        if (page.len() as u64) < aperture {
            return Err(format!(
                "a huge page here is {}, and `{bundle}` reaches {}.\n\
                 Make `aperture` at most {} in Harness.toml and generate again, or give \
                 the machine larger huge pages.",
                size_str(page.len() as u64),
                size_str(aperture),
                size_str(page.len() as u64)
            ));
        }
        // Off first: a run that died may have left the bundle on.
        let mut b = Batch::new();
        write_wide(&mut b, map, &format!("{bundle}_on"), 0)?;
        write_wide(&mut b, map, &format!("{bundle}_base"), page.bus_addr())?;
        write_wide(&mut b, map, &format!("{bundle}_on"), 1)?;
        bus.run(&b)?;
        let answer = (page.len() as u64, page.bus_addr());
        self.held.push((bundle.to_string(), page));
        Ok(answer)
    }

    /// Reads `len` bytes of the bundle's page at `at`.
    fn read(
        &mut self,
        bus: &mut Bus,
        map: &RegisterMap,
        bundle: &str,
        at: u64,
        len: u64,
    ) -> Result<Vec<u8>, String> {
        let span = host_span(bundle, self.reach(bus, map, bundle)?, at, len)?;
        if let Bus::Net(link) = bus {
            return link
                .hostmem_read(bundle, at, span.len())
                .map_err(|e| e.to_string());
        }
        // The card wrote the page; what it wrote must be seen here.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        Ok(self.page(bundle)?.as_slice()[span].to_vec())
    }

    /// The bytes of the page that `hostmem` may reach: the aperture of a
    /// bundle, or the whole page of the gate.
    fn reach(&mut self, bus: &Bus, map: &RegisterMap, bundle: &str) -> Result<u64, String> {
        match holder(map, bundle)? {
            Holder::Bundle(aperture) => {
                if matches!(bus, Bus::Net(_)) {
                    self.served(bundle)?;
                }
                Ok(aperture)
            }
            Holder::Gate if matches!(bus, Bus::Net(_)) => self.served(bundle),
            Holder::Gate => Ok(self.page(bundle)?.len() as u64),
        }
    }

    /// Writes `bytes` into the bundle's page at `at`.
    fn write(
        &mut self,
        bus: &mut Bus,
        map: &RegisterMap,
        bundle: &str,
        at: u64,
        bytes: &[u8],
    ) -> Result<(), String> {
        let span = host_span(
            bundle,
            self.reach(bus, map, bundle)?,
            at,
            bytes.len() as u64,
        )?;
        if let Bus::Net(link) = bus {
            return link
                .hostmem_write(bundle, at, bytes)
                .map_err(|e| e.to_string());
        }
        self.page(bundle)?.as_mut_slice()[span].copy_from_slice(bytes);
        // Before the card is told to read the page.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

fn no_page(bundle: &str) -> String {
    format!("`{bundle}` has no host memory yet. Give it a page first: `hostmem attach {bundle}`")
}

/// Turns bus mastering on before the card is given host memory. Nothing turns
/// it on otherwise, and a reboot turns it off.
fn let_card_master(bdf: &str) -> Result<(), String> {
    if hns_host::dma::enable_bus_master(bdf).map_err(|e| e.to_string())? {
        println!("{bdf}: bus mastering turned on");
    }
    Ok(())
}

/// The bytes a `host_mem` bundle may reach, from its `_aperture` register.
fn host_aperture(map: &RegisterMap, bundle: &str) -> Result<u64, String> {
    let found = map
        .get(&format!("{bundle}_aperture"))
        .ok()
        .filter(|r| r.role.as_deref() == Some("host_aperture"))
        .and_then(|r| r.value);
    if let Some(bytes) = found {
        return Ok(bytes);
    }
    let hosts: Vec<String> = map
        .registers
        .iter()
        .filter(|r| r.role.as_deref() == Some("host_aperture"))
        .filter_map(|r| r.bundle.clone())
        .map(|b| format!("`{b}`"))
        .collect();
    Err(if hosts.is_empty() {
        format!("`{bundle}` is not a `host_mem` bundle, and this design has none.")
    } else {
        format!(
            "`{bundle}` is not a `host_mem` bundle. This design has {}.",
            hosts.join(", ")
        )
    })
}

/// Checks that `[at, at + len)` is inside what the DUT may reach.
fn host_span(
    bundle: &str,
    aperture: u64,
    at: u64,
    len: u64,
) -> Result<std::ops::Range<usize>, String> {
    match at.checked_add(len) {
        Some(end) if end <= aperture => Ok(at as usize..end as usize),
        _ => Err(format!(
            "{len} bytes at {at:#x} do not fit in `{bundle}`, which reaches {} ({aperture:#x} bytes).",
            size_str(aperture)
        )),
    }
}

/// `hostmem read` and `hostmem write` move whole 32-bit words.
fn on_a_word(at: u64) -> Result<(), String> {
    if !at.is_multiple_of(4) {
        return Err(format!("{at:#x} is not on a word: give a multiple of 4."));
    }
    Ok(())
}

/// `hostmem`: hands host memory to a `host_mem` bundle and reaches into it.
fn hostmem(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    pages: &mut HostPages,
    cmd: &HostmemCmd,
) -> Result<(), String> {
    match cmd {
        HostmemCmd::Attach { bundle } => {
            let to = holder(map, bundle)?;
            let (size, addr) = pages.attach(cli, bus, map, bundle)?;
            match to {
                Holder::Bundle(aperture) => println!(
                    "{bundle}: {} of host memory at bus address {addr:#x}; the DUT reaches \
                     the first {}",
                    size_str(size),
                    size_str(aperture)
                ),
                Holder::Gate => println!(
                    "{bundle}: {} of host memory at bus address {addr:#x}; the gate passes \
                     descriptors into it",
                    size_str(size)
                ),
            }
            Ok(())
        }
        HostmemCmd::Detach { bundle } => pages.release(bus, map, bundle),
        HostmemCmd::Load { bundle, file, at } => {
            let bytes = std::fs::read(file).map_err(|e| read_error(file, e))?;
            pages.write(bus, map, bundle, *at, &bytes)?;
            println!("{bundle}: {} bytes at {at:#x}", bytes.len());
            Ok(())
        }
        HostmemCmd::Read { bundle, at, words } => {
            on_a_word(*at)?;
            let count = words.unwrap_or(1);
            let data = pages.read(bus, map, bundle, *at, 4 * count as u64)?;
            let words: Vec<u32> = data
                .chunks(4)
                .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
                .collect();
            // The same layout as `read` of a region.
            if count == 1 {
                println!("{}", show(&words));
            } else {
                for (i, line) in words.chunks(4).enumerate() {
                    let cells: Vec<String> =
                        line.iter().map(|word| format!("{word:08x}")).collect();
                    println!("{:#06x}  {}", *at as usize + 16 * i, cells.join(" "));
                }
            }
            Ok(())
        }
        HostmemCmd::Write { bundle, at, values } => {
            on_a_word(*at)?;
            let mut bytes = Vec::with_capacity(4 * values.len());
            for &value in values {
                let word = u32::try_from(value)
                    .map_err(|_| format!("{value:#x} does not fit in a 32-bit word."))?;
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            pages.write(bus, map, bundle, *at, &bytes)
        }
        HostmemCmd::Save {
            bundle,
            file,
            at,
            len,
        } => {
            let data = pages.read(bus, map, bundle, *at, *len)?;
            std::fs::write(file, &data)
                .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
            println!("{bundle}: {len} bytes from {at:#x} to {}", file.display());
            Ok(())
        }
    }
}

/// Move the data through the window, or have the card move it.
///
/// The size decides. `--pio` / `--dma` only override that choice, so the user
/// does not have to know which path is faster.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// Through the window. A `note` says why the fast path was not used.
    Window { note: Option<String> },
    /// The card moves it. With `forced`, a failed setup is an error instead
    /// of a fallback to the window.
    Card { forced: bool },
}

/// Chooses the route. It touches no hardware, so tests can run it.
///
/// `asked` is `Some(false)` for the window (`--pio`, `--threads`),
/// `Some(true)` for the card (`--dma`), and `None` to decide by size. `bytes`
/// is the amount this command moves, `above` the size where the card takes
/// over. `command` is the subcommand named in the fix of an error.
#[allow(clippy::too_many_arguments)]
fn route(
    map: &RegisterMap,
    master: &str,
    command: &str,
    bundle: &str,
    port: &MemPort,
    bytes: u64,
    above: u64,
    asked: Option<bool>,
) -> Result<Route, String> {
    let quiet = Route::Window { note: None };
    // Choose only over PCIe. Using the card over JTAG would test PCIe while
    // the user thinks they test JTAG. Speed must not swap what is tested.
    if asked == Some(true) && master != "pcie" {
        return Err(not_over_pcie(master, command));
    }
    if asked == Some(false) || master != "pcie" {
        return Ok(quiet);
    }
    let forced = asked == Some(true);
    // When the design cannot use the card, say why only if it was forced.
    // Otherwise use the window quietly; the answer never changes.
    if map.get("dma_base").is_err() {
        return if forced {
            Err(require_requester(map).unwrap_err())
        } else {
            Ok(quiet)
        };
    }
    let flat = matches!(port, MemPort::Region(_)) && port.entry_bytes() == port.words() * 4;
    if !flat {
        return if forced {
            Err(format!(
                "the requester cannot move `{bundle}`: the window does not show its bytes \
                 as the memory holds them (an indirect port, or entries that are not \
                 contiguous).\nDrop --dma for this bundle."
            ))
        } else {
            Ok(quiet)
        };
    }
    // The DMA engine is wired to one `dram` bundle only. Used for another
    // bundle, it would move that one instead: a write silently damages it,
    // and a read may "match" data an earlier run left with the same seed.
    match map.pcie.as_ref().and_then(|p| p.requester.as_deref()) {
        Some(name) if name == bundle => {}
        Some(name) => {
            return if forced {
                Err(format!(
                    "the card's requester is wired to `{name}`, not `{bundle}`. It would \
                     move `{name}` instead.\nDrop --dma for this bundle."
                ))
            } else {
                Ok(quiet)
            };
        }
        None => {
            // The user can fix this, so say it. It explains why a fast
            // command became slow.
            let why = "regs.json does not say which memory the card's requester reaches \
                       (it is older than that field).\nRegenerate it with \
                       `veryl harness gen`. The register layout is the same, so the \
                       bitstream on the card still matches.";
            return if forced {
                Err(why.to_string())
            } else {
                Ok(Route::Window {
                    note: Some(why.to_string()),
                })
            };
        }
    }
    if forced {
        Ok(Route::Card { forced: true })
    } else if bytes >= above {
        Ok(Route::Card { forced: false })
    } else {
        Ok(quiet)
    }
}

/// Gives the mover's page back once a command is done with it, however it
/// went.
fn close_mover(
    mover: Option<Mover>,
    bus: &mut Bus,
    map: &RegisterMap,
    result: Result<(), String>,
) -> Result<(), String> {
    match mover {
        Some(mover) => {
            let closed = mover.close(bus, map);
            result.and(closed)
        }
        None => result,
    }
}

/// Opens the chosen route. If the card cannot be set up on this machine, it
/// falls back to the window, unless the card was forced.
fn open_route(
    bus: &mut Bus,
    map: &RegisterMap,
    cli: &Cli,
    route: Route,
) -> Result<Option<Mover>, String> {
    match route {
        Route::Window { note } => {
            if let Some(note) = note {
                println!(
                    "not using the card's requester: {}",
                    note.lines().next().unwrap_or(&note)
                );
            }
            Ok(None)
        }
        Route::Card { forced: true } => Mover::new(bus, map, cli).map(Some),
        // Fall back to the window: only the speed changes, not the answer.
        // Still say so, or a slow run has no explanation.
        Route::Card { forced: false } => match Mover::new(bus, map, cli) {
            Ok(mover) => Ok(Some(mover)),
            Err(why) => {
                println!(
                    "not using the card's requester: {}",
                    why.lines().next().unwrap_or(&why)
                );
                Ok(None)
            }
        },
    }
}

/// The value written to the receiving side. Unwritten bytes keep it, so "not
/// arrived" and "wrong data" look different.
const POISON: u8 = 0xa5;

/// Moves data with the card instead of the window. Reads and writes share one
/// page.
///
/// Through the window, reads top out at 1.30us per word, and posted writes
/// still take 75 s for 2GB. The card measured 947.7 MB/s to the host and
/// 1521.7 MB/s to the card.
///
/// The page and its size are written once. After that, each descriptor
/// rewrites only four registers.
struct Mover {
    page: MoverPage,
    /// Bytes per descriptor: the smaller of the length field limit and the
    /// page size, rounded down to 4KB (the borrowed engine splits TLPs at 4KB).
    chunk: usize,
    /// The gate's refusal counts so far. Compare differences: the counters
    /// saturate and never return to 0.
    refused: u32,
    blocked: u32,
    /// Silent-loss counts when opened. The difference is reported at the end.
    losses: Option<Losses>,
    /// Time spent starting descriptors and waiting for them: the register
    /// traffic, and the card's transfer where no copy hides it.
    /// `bench --suite` reports it beside the total.
    fired: std::time::Duration,
    /// The descriptor still running. The page has two halves, so the next
    /// copy can use the other one meanwhile.
    pending: Option<Fired>,
}

/// The page the card moves data through.
enum MoverPage {
    /// In this process.
    Local(hns_host::dma::Buffer),
    /// In the memory of the `hio serve` machine, which also set the gate.
    /// Data goes to and from it through `scratch`.
    Served {
        len: usize,
        bus_addr: u64,
        scratch: Vec<u8>,
    },
}

impl MoverPage {
    fn len(&self) -> usize {
        match self {
            MoverPage::Local(buffer) => buffer.len(),
            MoverPage::Served { len, .. } => *len,
        }
    }

    fn bus_addr(&self) -> u64 {
        match self {
            MoverPage::Local(buffer) => buffer.bus_addr(),
            MoverPage::Served { bus_addr, .. } => *bus_addr,
        }
    }
}

impl Mover {
    fn new(bus: &mut Bus, map: &RegisterMap, cli: &Cli) -> Result<Mover, String> {
        require_requester(map)?;
        let Some(pcie) = &map.pcie else {
            return Err(
                "regs.json has no `pcie` section, so there is no card to move data with."
                    .to_string(),
            );
        };
        let page = match bus {
            // The server takes the page and sets the gate: a client may not.
            Bus::Net(link) => {
                let (len, bus_addr) = link.hostmem_attach(GATE).map_err(|e| e.to_string())?;
                MoverPage::Served {
                    len: len as usize,
                    bus_addr,
                    scratch: vec![0; len as usize],
                }
            }
            _ => {
                let bdf = find_bdf(cli, pcie)?;
                let_card_master(&bdf)?;
                let buffer = hns_host::dma::Buffer::huge(&bdf).map_err(|e| e.to_string())?;
                require_idle(bus, map, &bdf)?;
                // Set the page once; the gate refuses a descriptor outside it.
                let mut b = Batch::new();
                write_wide(&mut b, map, "dma_base", buffer.bus_addr())?;
                write_wide(&mut b, map, "dma_size", buffer.len() as u64)?;
                bus.run(&b)?;
                MoverPage::Local(buffer)
            }
        };
        if matches!(page, MoverPage::Served { .. }) {
            require_idle(bus, map, "<the card>")?;
        }

        // Reset the limits, so a value left by `dma-fire --mps` is not used.
        let mut b = Batch::new();
        write_wide(&mut b, map, "dma_mps_limit", 0)?;
        write_wide(&mut b, map, "dma_mrrs_limit", 0)?;
        bus.run(&b)?;
        let counters = dma_counters(bus, map)?;
        let losses = Losses::read(bus, map)?;

        let len_bits = map.get("dma_len").map(|r| r.width).unwrap_or(20);
        let most = ((1u64 << len_bits) - 1) as usize;
        // Half the page, so one half can be copied while the card moves the
        // other.
        let chunk = most.min(page.len() / 2) & !0xfff;
        Ok(Mover {
            page,
            chunk,
            refused: counters.out_of_range,
            blocked: counters.while_busy,
            losses,
            fired: std::time::Duration::ZERO,
            pending: None,
        })
    }

    /// Reports what was silently lost since opening. It reports even when the
    /// data matched: then the loss only hit a range that was not tested.
    fn report_losses(&mut self, bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
        self.drain(bus, map)?;
        let (Some(before), Some(now)) = (self.losses, Losses::read(bus, map)?) else {
            return Ok(());
        };
        for line in now.since(&before) {
            println!("lost on the way: {line}");
        }
        Ok(())
    }

    /// Moves `len` bytes from memory offset `at` to the host and returns them.
    ///
    /// `next` is the range the caller will fetch after this one. The card
    /// starts on it into the other half of the page while this one is copied
    /// out, so the copy and the card's transfer overlap.
    fn fetch(
        &mut self,
        bus: &mut Bus,
        map: &RegisterMap,
        at: u64,
        len: usize,
        next: Option<u64>,
    ) -> Result<&[u8], String> {
        let started = match self.pending {
            Some(p) if !p.to_card && p.at == at && p.len == len => p,
            _ => {
                self.drain(bus, map)?;
                self.poison(bus, 0, len)?;
                self.start(bus, map, at, len, false, 0)?
            }
        };
        self.pending = None;
        let half = started.half;
        match next {
            Some(next) => {
                let other = 1 - half;
                self.poison(bus, other, len)?;
                self.wait(bus, map, started)?;
                self.pending = Some(self.start(bus, map, next, len, false, other)?);
            }
            None => self.wait(bus, map, started)?,
        }
        let from = half * self.chunk;
        match (&mut self.page, bus) {
            (MoverPage::Served { scratch, .. }, Bus::Net(link)) => {
                let got = link
                    .hostmem_read(GATE, from as u64, len)
                    .map_err(|e| e.to_string())?;
                scratch[..len].copy_from_slice(&got);
                Ok(&scratch[..len])
            }
            (MoverPage::Local(buffer), _) => Ok(&buffer.as_slice()[from..from + len]),
            (MoverPage::Served { .. }, _) => unreachable!("a served page comes over `--connect`"),
        }
    }

    /// Fills half of the page with the poison. Data left by an earlier
    /// descriptor would look like a good read even if nothing arrived, and in
    /// a write-then-read test it is exactly the expected value.
    fn poison(&mut self, bus: &mut Bus, half: usize, len: usize) -> Result<(), String> {
        let from = half * self.chunk;
        match (&mut self.page, bus) {
            (MoverPage::Served { scratch, .. }, Bus::Net(link)) => {
                scratch[..len].fill(POISON);
                link.hostmem_write(GATE, from as u64, &scratch[..len])
                    .map_err(|e| e.to_string())
            }
            (MoverPage::Local(buffer), _) => {
                buffer.as_mut_slice()[from..from + len].fill(POISON);
                Ok(())
            }
            (MoverPage::Served { .. }, _) => unreachable!("a served page comes over `--connect`"),
        }
    }

    /// Gives the page back and closes the gate, so the card cannot be fired
    /// at a page that is freed.
    fn close(mut self, bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
        let drained = self.drain(bus, map);
        let closed = match (self.page, bus) {
            (MoverPage::Served { .. }, Bus::Net(link)) => {
                link.hostmem_detach(GATE).map_err(|e| e.to_string())
            }
            (_, bus) => {
                let mut b = Batch::new();
                write_wide(&mut b, map, "dma_size", 0)?;
                bus.run(&b)?;
                Ok(())
            }
        };
        drained.and(closed)
    }

    /// Moves the `len` bytes that `fill` writes to memory offset `at`.
    ///
    /// It returns once the card has started. `fill` writes the half of the
    /// page the card is not reading, so it overlaps the previous descriptor.
    /// `drain` waits for the last one.
    fn send(
        &mut self,
        bus: &mut Bus,
        map: &RegisterMap,
        at: u64,
        len: usize,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<(), String> {
        let half = match self.pending {
            Some(p) if p.to_card => 1 - p.half,
            _ => {
                self.drain(bus, map)?;
                0
            }
        };
        let from = half * self.chunk;
        match (&mut self.page, &mut *bus) {
            (MoverPage::Served { scratch, .. }, Bus::Net(link)) => {
                fill(&mut scratch[..len]);
                link.hostmem_write(GATE, from as u64, &scratch[..len])
                    .map_err(|e| e.to_string())?;
            }
            (MoverPage::Local(buffer), _) => fill(&mut buffer.as_mut_slice()[from..from + len]),
            (MoverPage::Served { .. }, _) => unreachable!("a served page comes over `--connect`"),
        }
        self.drain(bus, map)?;
        self.pending = Some(self.start(bus, map, at, len, true, half)?);
        Ok(())
    }

    /// Waits for the descriptor still running, if any.
    fn drain(&mut self, bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
        match self.pending.take() {
            Some(p) => self.wait(bus, map, p),
            None => Ok(()),
        }
    }

    /// Fires one descriptor on half of the page and returns without waiting.
    fn start(
        &mut self,
        bus: &mut Bus,
        map: &RegisterMap,
        at: u64,
        len: usize,
        to_card: bool,
        half: usize,
    ) -> Result<Fired, String> {
        use std::sync::atomic::{Ordering, fence};

        let started = std::time::Instant::now();
        // The page writes must be visible before `go`. They are plain memory
        // and `go` is volatile MMIO, so nothing else orders them.
        fence(Ordering::SeqCst);
        let mut b = Batch::new();
        // Write the direction every time; reads and writes share the page.
        write_wide(&mut b, map, "dma_dir", u64::from(to_card))?;
        write_wide(
            &mut b,
            map,
            "dma_pcie_addr",
            self.page.bus_addr() + (half * self.chunk) as u64,
        )?;
        write_wide(&mut b, map, "dma_axi_addr", at)?;
        write_wide(&mut b, map, "dma_len", len as u64)?;
        write_wide(&mut b, map, "dma_go", 1)?;
        let ran = bus.run(&b);
        self.fired += started.elapsed();
        ran?;
        Ok(Fired {
            at,
            len,
            to_card,
            half,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
        })
    }

    /// Waits until a descriptor finishes and checks how it went.
    fn wait(&mut self, bus: &mut Bus, map: &RegisterMap, fired: Fired) -> Result<(), String> {
        let started = std::time::Instant::now();
        let waited = self.wait_once(bus, map, fired);
        self.fired += started.elapsed();
        waited
    }

    fn wait_once(&mut self, bus: &mut Bus, map: &RegisterMap, fired: Fired) -> Result<(), String> {
        use std::sync::atomic::{Ordering, fence};

        let Fired {
            at, len, to_card, ..
        } = fired;
        let way = if to_card { "to" } else { "from" };
        // Over `--connect` each batch costs a TCP round trip, so each poll
        // also reads the gate's status. A batch runs in order, so when `busy`
        // reads 0 the status read after it is the one after this descriptor.
        // Locally a batch is one MMIO read after another and saves nothing,
        // so a poll reads only `busy`.
        let together = matches!(bus, Bus::Net(_));
        let mut poll = Batch::new();
        let busy = poll.read(offset_of(map, "dma_busy")?);
        let status = together
            .then(|| GateStatus::queue(&mut poll, map))
            .transpose()?;
        // PCIe ordering: the read of `busy` cannot pass earlier MemWr. Once
        // `busy` reads 0, the writes to the host have landed.
        let reads = loop {
            let reads = bus.run(&poll)?;
            if reads[busy] == 0 {
                break reads;
            }
            if std::time::Instant::now() > fired.deadline {
                return Err(format!(
                    "the engine did not finish moving {len} bytes {way} 0x{at:x} within 5 \
                     seconds.\nCheck that the memory answers (`hio read` the region) and \
                     that the link is up."
                ));
            }
        };
        fence(Ordering::SeqCst);
        let after = match status {
            Some(queued) => queued.take(&reads),
            None => {
                let mut b = Batch::new();
                let queued = GateStatus::queue(&mut b, map)?;
                queued.take(&bus.run(&b)?)
            }
        };

        // "Not sent" is not "not arrived". `hns::dma_gate` counts refusals;
        // without this check they would only show as a full mismatch.
        if after.out_of_range != self.refused {
            self.refused = after.out_of_range;
            return Err(format!(
                "the gate refused a descriptor: 0x{at:x} + {len} bytes against a page of {} \
                 bytes at 0x{:x}.",
                self.page.len(),
                self.page.bus_addr()
            ));
        }
        if after.while_busy != self.blocked {
            self.blocked = after.while_busy;
            return Err(
                "the gate was still busy with an earlier descriptor, so it did not take this \
                 one.\nAnother `hio` may be driving the card. If not, reprogram it to clear \
                 the engine."
                    .to_string(),
            );
        }
        // `error` is the status of the last descriptor; success sets it to 0.
        if after.error != 0 {
            return Err(format!(
                "the engine reported error {} ({}) moving {len} bytes {way} 0x{at:x}.\n\
                 `hio check` shows the host side. `hio read` the region to see whether \
                 the memory answers.",
                after.error,
                engine_error(to_card, after.error)
            ));
        }
        Ok(())
    }
}

/// A descriptor the card was given and not yet seen to finish.
#[derive(Clone, Copy)]
struct Fired {
    at: u64,
    len: usize,
    to_card: bool,
    /// Which half of the page it uses.
    half: usize,
    deadline: std::time::Instant,
}

/// Names an error code from the borrowed DMA engine.
///
/// The table depends on the direction. The read side (`pcie_us_axi_dma_rd.v`)
/// and the write side (`pcie_us_axi_dma_wr.v`) number codes differently: 10
/// is a completion UR on one and an AXI write SLVERR on the other.
fn engine_error(to_card: bool, code: u32) -> &'static str {
    if to_card {
        match code {
            0 => "none",
            1 => "timeout",
            2 => "parity",
            4 => "AXI read SLVERR",
            5 => "AXI read DECERR",
            6 => "AXI write SLVERR",
            7 => "AXI write DECERR",
            8 => "function level reset",
            9 => "completion poisoned",
            10 => "completion status UR: the host refused the read",
            11 => "completion status CA",
            _ => "unknown",
        }
    } else {
        match code {
            0 => "none",
            1 => "parity",
            2 => "completion poisoned",
            3 => "completion status UR",
            4 => "completion status CRS",
            5 => "completion status CA",
            6 => "function level reset",
            8 => "AXI read SLVERR",
            9 => "AXI read DECERR",
            10 => "AXI write SLVERR",
            11 => "AXI write DECERR",
            15 => "timeout",
            _ => "unknown",
        }
    }
}

/// Checks that the DMA engine is idle, before firing.
///
/// If an earlier descriptor never finished, `busy` stays high and the gate
/// ignores the next `go` (only `blocked` grows). Firing without bus mastering
/// causes this, and turning bus mastering on later does not clear it: the
/// request was lost, and only reprogramming helps (seen on VCU118).
fn require_idle(bus: &mut Bus, map: &RegisterMap, bdf: &str) -> Result<(), String> {
    if rd(bus, offset_of(map, "dma_busy")?)? == 0 {
        return Ok(());
    }
    let done = rd(bus, offset_of(map, "dma_done")?)?;
    Err(format!(
        "the engine is still busy with an earlier descriptor that never finished ({done} \
         finished before it), so it will not take another.\n\
         This happens when the card fired without bus mastering. Turning bus mastering on \
         later does not clear it. Reprogram the card. The rescan turns decoding and the \
         IOMMU setting back to their defaults, so finish with `check` (hio turns bus \
         mastering on itself):\n\n\
         \x20   echo 1 | sudo tee /sys/bus/pci/devices/{bdf}/remove\n\
         \x20   sudo \"$(command -v hio)\" program\n\
         \x20   echo 1 | sudo tee /sys/bus/pci/rescan\n\
         \x20   echo 1 | sudo tee /sys/bus/pci/devices/{bdf}/enable\n\
         \x20   sudo \"$(command -v hio)\" -p check"
    ))
}

/// Counts of silent losses on the way. All are saturating counters, so
/// compare differences.
///
/// - `rq_drops`: RQ TLPs the hard block dropped. A TLP whose `tvalid` falls
///   in the middle is nullified, and nothing reaches the host (PG213).
/// - `rc_cor` / `rc_uncor`: completions the borrowed read engine discarded.
///   Those bytes are not written to memory.
///
/// An older `regs.json` has none of these, and then nothing is counted.
///
/// `dma_rq_gaps` (TLPs with a gap inside) is left out. On VCU118 nearly every
/// TLP has one, and `hns::tlp_hold` buffers it, so it is normal, not a loss.
/// `dump` shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Losses {
    rq_drops: u32,
    rc_cor: u32,
    rc_uncor: u32,
}

impl Losses {
    fn read(bus: &mut Bus, map: &RegisterMap) -> Result<Option<Losses>, String> {
        if map.get("dma_rq_drops").is_err() {
            return Ok(None);
        }
        Ok(Some(Losses {
            rq_drops: rd(bus, offset_of(map, "dma_rq_drops")?)?,
            rc_cor: rd(bus, offset_of(map, "dma_rc_cor")?)?,
            rc_uncor: rd(bus, offset_of(map, "dma_rc_uncor")?)?,
        }))
    }

    /// Describes each count that grew since `before`. Empty if none grew.
    fn since(&self, before: &Losses) -> Vec<String> {
        let mut out = Vec::new();
        let rq = self.rq_drops.wrapping_sub(before.rq_drops);
        if rq != 0 {
            out.push(format!(
                "the PCIe block dropped {rq} request TLP(s) (dma_rq_drops +{rq})"
            ));
        }
        let cor = self.rc_cor.wrapping_sub(before.rc_cor);
        if cor != 0 {
            out.push(format!(
                "the read engine discarded {cor} completion(s) as unexpected, poisoned or \
                 failed (dma_rc_cor +{cor})"
            ));
        }
        let uncor = self.rc_uncor.wrapping_sub(before.rc_uncor);
        if uncor != 0 {
            out.push(format!(
                "the read engine discarded {uncor} completion(s) as malformed or timed out \
                 (dma_rc_uncor +{uncor})"
            ));
        }
        out
    }
}

/// The gate's counters. "Not sent" and "sent but failed" are counted apart.
struct DmaCounters {
    done: u32,
    out_of_range: u32,
    while_busy: u32,
    error: u32,
}

fn dma_counters(bus: &mut Bus, map: &RegisterMap) -> Result<DmaCounters, String> {
    let mut b = Batch::new();
    let done = b.read(offset_of(map, "dma_done")?);
    let status = GateStatus::queue(&mut b, map)?;
    let reads = bus.run(&b)?;
    let GateStatus {
        out_of_range,
        while_busy,
        error,
    } = status.take(&reads);
    Ok(DmaCounters {
        done: reads[done],
        out_of_range,
        while_busy,
        error,
    })
}

/// What a descriptor needs checked after it: the counters without `done`.
struct GateStatus {
    out_of_range: u32,
    while_busy: u32,
    error: u32,
}

/// The reads of a `GateStatus`, queued in a batch.
#[derive(Clone, Copy)]
struct QueuedStatus([ReadHandle; 3]);

impl GateStatus {
    fn queue(b: &mut Batch, map: &RegisterMap) -> Result<QueuedStatus, String> {
        Ok(QueuedStatus([
            b.read(offset_of(map, "dma_oor")?),
            b.read(offset_of(map, "dma_blocked")?),
            b.read(offset_of(map, "dma_error")?),
        ]))
    }
}

impl QueuedStatus {
    fn take(self, reads: &Reads) -> GateStatus {
        let [oor, blocked, error] = self.0;
        GateStatus {
            out_of_range: reads[oor],
            while_busy: reads[blocked],
            error: reads[error],
        }
    }
}

/// Queues a write to a register wider than 32 bits: lowest word first, as
/// many words as the map says.
fn write_wide(b: &mut Batch, map: &RegisterMap, name: &str, value: u64) -> Result<(), String> {
    let offset = offset_of(map, name)?;
    for (w, word) in wide_words(value, words_of(map, name))
        .into_iter()
        .enumerate()
    {
        b.write(offset + 4 * w as u32, word);
    }
    Ok(())
}

/// Splits a wide value into words. Word `i` is bits `[32i+31 : 32i]`. This
/// order is fixed by `regs.json` and matches the decode in the RTL.
fn wide_words(value: u64, words: usize) -> Vec<u32> {
    (0..words).map(|w| (value >> (32 * w)) as u32).collect()
}

fn rd(bus: &mut Bus, addr: u32) -> Result<u32, String> {
    Ok(bus.read32(addr)?)
}

/// Puts the DUT into reset or takes it out.
///
/// After the write, it reads until the state changes. Host timing is not
/// used: the hardware keeps the minimum assert width. The DUT enters reset
/// after the fence closes, and leaves it after everything downstream drains.
fn reset(bus: &mut Bus, map: &RegisterMap, hold: bool, release: bool) -> Result<(), String> {
    let (Ok(req), Ok(state)) = (map.get("dut_reset"), map.get("dut_reset_state")) else {
        return Err(
            "this design has no DUT reset: regs.json carries no `dut_reset`.\n\
                    Regenerate it with this veryl-harness and synthesize again."
                .to_string(),
        );
    };
    let (req, state) = (req.offset as u32, state.offset as u32);
    // Out of reset the hart runs, so an instruction trace records again. If
    // it halts at reset instead, `hio cpu` pauses the trace before it acts.
    let pauses = trace_pauses(map);

    let mut set = |on: bool| -> Result<(), String> {
        let mut b = Batch::new();
        if !on {
            for pause in &pauses {
                b.write(*pause, 0);
            }
        }
        b.write(req, u32::from(on));
        bus.run(&b)?;
        // One read takes about 1ms over JTAG and microseconds over PCIe.
        // After 2 s, something is stuck on either transport.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if rd(bus, state)? & 1 == u32::from(on) {
                return Ok(());
            }
        }
        Err(if on {
            "the DUT did not enter reset within 2 s.\n\
             The harness waits for the DUT to finish an AXI handshake it has started. \
             If the memory is not calibrated, that never happens: run `hio check`."
                .to_string()
        } else {
            "the DUT did not leave reset within 2 s.\n\
             The harness waits until the memory has answered everything the DUT sent. \
             Run `hio check` to see if the memory is calibrated."
                .to_string()
        })
    };

    if release {
        set(false)?;
        println!("ok: the DUT is running");
    } else if hold {
        set(true)?;
        println!("ok: the DUT is held in reset. Release it with: hio reset --release");
    } else {
        set(true)?;
        set(false)?;
        println!("ok: the DUT was reset");
    }
    Ok(())
}

/// Checks that the board runs the local register map.
///
/// The heartbeat UART prints the same values without any transport, so this
/// is a second, independent check.
fn id(bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
    let (magic, hash) = bus.identity(map)?;
    println!("magic    {magic:#010x} (expected {:#010x})", map.magic);
    println!("map hash {hash:#010x} (expected {:#010x})", map.map_hash);
    println!("dut      {}", map.dut);
    hns_host::bus::check_identity(magic, hash, map)?;
    report_timeouts(bus, map)?;
    let what = if matches!(bus, Bus::Net(link) if link.info().kind == "sim") {
        "the simulation"
    } else {
        "the board"
    };
    println!("ok: {what} is running this register map");
    Ok(())
}

/// Shows how many times the window answered on its own.
///
/// The window does not wait forever for a terminator. After a limit it
/// returns `SLVERR` and 0, and counts it here. Over PCIe that `SLVERR` never
/// reaches the host (the borrowed CQ/CC bridge does not convert `rresp`), so
/// this count is the only way to tell whether a read value is real.
///
/// The count is w1c: writing a nonzero value clears it. If it is not cleared,
/// every later read shows nonzero, and a new timeout cannot be seen.
///
/// Older maps do not have it; then this does nothing.
fn report_timeouts(bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
    if map.get("harness_timeout").is_err() {
        return Ok(());
    }
    let n = rd(bus, offset_of(map, "harness_timeout")?)?;
    println!("timeouts {n}");
    if n != 0 {
        println!(
            "  the window answered on its own {n} time(s): a terminator did not answer \
             in time, so the window returned 0.\n  \
             With `dram`, read <bundle>_calib first. The controller needs tens of ms to \
             calibrate and refuses the bus until then.\n  \
             After reading it, clear the count with `hio write harness_timeout 1`, so the \
             next one shows as new."
        );
    }
    Ok(())
}

/// Resolves a register name or a byte offset.
fn offset_of(map: &RegisterMap, who: &str) -> Result<u32, String> {
    if who.starts_with("0x") || who.starts_with("0X") {
        let offset = parse_u64(who)?;
        // Refuse an offset outside the window before sending it. The bridge
        // carries only the window's address bits, so a larger offset silently
        // wraps (on the board, `0x1018` returned the magic at `0x18`). The RTL
        // cannot detect this. Likewise, the window reads whole words, so an
        // unaligned offset silently becomes the word below it.
        if offset % 4 != 0 {
            return Err(format!(
                "0x{offset:x} is not on a word boundary.\nThe window is read one \
                 32-bit word at a time. Use 0x{:x} for the word it falls in.",
                offset & !3
            ));
        }
        if offset + 4 > map.size_bytes as u64 {
            return Err(format!(
                "0x{offset:x} is past the end of the window (0x0 .. 0x{:x}).\nThe \
                 bridge carries {} address bits, so it would wrap around to another \
                 register without an error. `dump` lists what is there.",
                map.size_bytes - 4,
                map.addr_bits()
            ));
        }
        return Ok(offset as u32);
    }
    map.get(who)
        .map(|r| r.offset as u32)
        .map_err(|e| e.to_string())
}

fn words_of(map: &RegisterMap, who: &str) -> usize {
    map.get(who).map(|r| r.words).unwrap_or(1)
}

/// The body of `read`. Both the command line and `run` call it, so a script
/// behaves exactly like the command line.
fn do_read(
    bus: &mut Bus,
    map: &RegisterMap,
    who: &str,
    at: Option<u64>,
    words: Option<usize>,
) -> Result<(), String> {
    // Regions and registers share one namespace, so a name is one or the other.
    if let Some(region) = map.region(who) {
        let at = at.ok_or_else(|| {
            format!(
                "`{who}` is a region, so it needs an offset: `hio read {who} 0x0 [words]`.\n\
                     It covers {} bytes ({} entries of {}). `dump` lists registers, \
                     not regions.",
                region.depth as usize * region.entry_bytes,
                region.depth,
                region.entry_bytes
            )
        })?;
        let count = words.unwrap_or(1);
        let words = read_region(bus, map, region, at, count)?;
        // N words of a region are N values, not one wide value. Joined like a
        // register they read as `0xc0de0003c0de0002...`. Print a hexdump
        // instead: 16 bytes per line, split every 4 bytes. A single word is
        // printed as a plain value, like a register, so it can be passed on.
        if count == 1 {
            println!("{}", show(&words));
        } else {
            for (i, line) in words.chunks(4).enumerate() {
                let cells: Vec<String> = line.iter().map(|word| format!("{word:08x}")).collect();
                println!("{:#06x}  {}", at as usize + 16 * i, cells.join(" "));
            }
        }
        return Ok(());
    }
    if at.is_some() {
        return Err(format!(
            "`{who}` is a register, so it takes no offset.\n\
                 Only regions take one. This map has {}.",
            region_list(map)
        ));
    }
    let words = read_reg(bus, map, who)?;
    println!("{}", show(&words));
    Ok(())
}

/// The body of `wait`. Shared the same way as `do_read`.
fn do_wait(
    bus: &mut Bus,
    map: &RegisterMap,
    who: &str,
    values: &[u64],
    mask: Option<u64>,
    timeout: Option<std::time::Duration>,
) -> Result<(), String> {
    let word = |what: &str, v: u64| {
        u32::try_from(v).map_err(|_| {
            format!("the {what} {v:#x} is wider than 32 bits; `wait` compares one word.")
        })
    };
    let mut what = format!("`{who}`");
    let (addr, want) = if let Some(region) = map.region(who) {
        let [at, want] = values else {
            return Err(format!(
                "`{who}` is a region, so `wait` needs an offset and a value: \
                 `hio wait {who} 0x0 0x1`."
            ));
        };
        not_held(bus, map, region)?;
        hns_host::region::span(region, *at, 1)?;
        let (page, addr, _) = hns_host::region::pages(region, *at, 1)
            .into_iter()
            .next()
            .expect("span checked one word");
        // The page stays set for this master, so the reads below see it.
        let mut b = hns_host::region::batch(region);
        hns_host::region::set_page(&mut b, map, region, page, bus.master())?;
        bus.run(&b)?;
        what = format!("`{who}` at {at:#x}");
        (addr, word("value", *want)?)
    } else {
        let [want] = values else {
            return Err(format!(
                "`{who}` is a register, so `wait` takes a value and no offset: \
                 `hio wait {who} 0x1`. Only regions take an offset. This map has {}.",
                region_list(map)
            ));
        };
        if words_of(map, who) != 1 {
            return Err(format!(
                "`{who}` is {} words wide; `wait` compares one word. \
                 Wait on a one-word register.",
                words_of(map, who)
            ));
        }
        (offset_of(map, who)?, word("value", *want)?)
    };
    let mask = word("mask", mask.unwrap_or(0xffff_ffff))?;
    if want & !mask != 0 {
        return Err(format!(
            "the value {want:#x} has bits outside the mask {mask:#x}, so it can never match."
        ));
    }
    let waited = bus.wait_for(
        addr,
        mask,
        want,
        timeout.unwrap_or(std::time::Duration::MAX),
    )?;
    if waited.matched {
        return Ok(());
    }
    Err(format!(
        "{what} did not reach {want:#x} (mask {mask:#x}) within {:.3} s; it reads {:#x}.",
        waited.elapsed.as_secs_f64(),
        waited.value
    ))
}

/// The body of `write`. Shared the same way as `do_read`.
fn do_write(bus: &mut Bus, map: &RegisterMap, who: &str, values: &[u64]) -> Result<(), String> {
    if let Some(region) = map.region(who) {
        let (at, rest) = values.split_first().expect("clap requires one value");
        if rest.is_empty() {
            return Err(format!(
                "`{who}` is a region, so a write needs an offset and at least one word: \
                     `hio write {who} 0x0 0xdeadbeef`.\n\
                     Only `0x{at:x}` was given. hio does not guess whether it is the offset \
                     or the word."
            ));
        }
        return write_region(bus, map, region, *at, rest);
    }
    write_reg(bus, map, who, values)
}

/// Lists the region names, so an error can say what does exist.
fn region_list(map: &RegisterMap) -> String {
    if map.regions.is_empty() {
        "none".to_string()
    } else {
        map.regions
            .iter()
            .map(|region| region.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A batch for one memory. Replayable only for a region.
///
/// An indirect port is not: each write to `mdata` advances the address by
/// one, so a second write lands in another entry.
fn mem_batch(port: &MemPort<'_>) -> Batch {
    let mut b = Batch::new();
    if let MemPort::Region(region) = port
        && region.is_idempotent()
    {
        b.replayable();
    }
    b
}

/// Makes sure a region can answer before it is touched. Otherwise the window
/// waits out its timeout and answers with an error, which the JTAG bridge
/// keeps until the FPGA is configured again.
///
/// - A `dram` answers only once its controller has calibrated, which takes
///   a while after configuration. It is waited for, then refused.
/// - A slave of the DUT is not driven while the DUT is held in reset.
fn not_held(bus: &mut Bus, map: &RegisterMap, region: &hns_regs::Region) -> Result<(), String> {
    calibrated(bus, map, &region.name)?;
    if !region.held_in_dut_reset {
        return Ok(());
    }
    let Ok(state) = map.get("dut_reset_state") else {
        return Ok(());
    };
    if rd(bus, state.offset as u32)? & 1 == 1 {
        return Err(format!(
            "the DUT is held in reset, and `{}` is a slave inside it: the harness does not \
             drive it until the DUT runs again. The access was not made.\n\
             Release the DUT first: hio reset --release",
            region.name
        ));
    }
    Ok(())
}

/// How long a `dram` is given to calibrate. The VCU118's DDR4 was done within
/// 2 s of `program`; the Arty's DDR3 before `program` returned.
const CALIBRATION_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Waits until the memory controller behind `bundle` has calibrated, if the
/// bundle has one (`<bundle>_calib`).
fn calibrated(bus: &mut Bus, map: &RegisterMap, bundle: &str) -> Result<(), String> {
    let Ok(calib) = map.get(&format!("{bundle}_calib")) else {
        return Ok(());
    };
    let offset = calib.offset as u32;
    let start = std::time::Instant::now();
    loop {
        if rd(bus, offset)? & 1 == 1 {
            return Ok(());
        }
        if start.elapsed() > CALIBRATION_WAIT && map_uses_ps7(map) {
            return Err(format!(
                "`{bundle}` is not ready ({bundle}_calib is 0): its memory is the Zynq PS's, \
                 and the PS is not set up. The access was not made.\n\
                 The PS is set up by software after every power-up. `hio program` does it \
                 after the bitstream; otherwise run `hio dap ps7-init <ps7_init.tcl>` \
                 (the file is beside the bitstream)."
            ));
        }
        if start.elapsed() > CALIBRATION_WAIT {
            return Err(format!(
                "`{bundle}` is not calibrated yet ({bundle}_calib is 0 after {} s): its memory \
                 controller answers nothing until it is. The access was not made.\n\
                 Calibration runs once after configuration. If it never ends, check the \
                 memory clock and the board reset.",
                CALIBRATION_WAIT.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Whether the map's target reaches its memory through a Zynq PS.
fn map_uses_ps7(map: &RegisterMap) -> bool {
    map.target
        .as_deref()
        .and_then(|name| hns_targets::resolve(name, &[]).ok())
        .as_ref()
        .and_then(hns_targets::dram)
        .is_some_and(|d| d.is_ps7())
}

/// Reads a region, one round trip per window page.
fn read_region(
    bus: &mut Bus,
    map: &RegisterMap,
    region: &hns_regs::Region,
    at: u64,
    words: usize,
) -> Result<Vec<u32>, String> {
    not_held(bus, map, region)?;
    let master = bus.master();
    hns_host::region::span(region, at, words)?;
    let mut out = Vec::new();
    for (page, addr, count) in hns_host::region::pages(region, at, words) {
        let mut b = hns_host::region::batch(region);
        hns_host::region::set_page(&mut b, map, region, page, master)?;
        let handles: Vec<_> = (0..count).map(|i| b.read(addr + 4 * i as u32)).collect();
        let got = bus.run(&b)?;
        out.extend(handles.into_iter().map(|h| got[h]));
    }
    Ok(out)
}

/// Writes a region, one round trip per window page.
fn write_region(
    bus: &mut Bus,
    map: &RegisterMap,
    region: &hns_regs::Region,
    at: u64,
    values: &[u64],
) -> Result<(), String> {
    not_held(bus, map, region)?;
    let master = bus.master();
    hns_host::region::span(region, at, values.len())?;
    let mut done = 0usize;
    for (page, addr, count) in hns_host::region::pages(region, at, values.len()) {
        let mut b = hns_host::region::batch(region);
        hns_host::region::set_page(&mut b, map, region, page, master)?;
        for i in 0..count {
            b.write(addr + 4 * i as u32, values[done + i] as u32);
        }
        bus.run(&b)?;
        done += count;
    }
    Ok(())
}

/// Reads a register in one round trip, however many words it has.
fn read_reg(bus: &mut Bus, map: &RegisterMap, who: &str) -> Result<Vec<u32>, String> {
    let base = offset_of(map, who)?;
    let mut out = vec![0u32; words_of(map, who)];
    bus.read_burst(base, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Writes a register in one round trip. This is about order, not only speed:
/// `mdata` is written lowest word first and takes its value when the highest
/// word is written. One batch keeps that order.
fn write_reg(bus: &mut Bus, map: &RegisterMap, who: &str, values: &[u64]) -> Result<(), String> {
    if let Ok(r) = map.get(who)
        && r.access == Access::Ro
    {
        return Err(format!(
            "`{who}` is read-only.\n\
             It is a DUT output. Only `rw` registers (DUT inputs) can be written."
        ));
    }
    let base = offset_of(map, who)?;
    let words = words_of(map, who);

    // A single value is split across up to two words.
    let plan: Vec<u32> = if values.len() == 1 && words <= 2 {
        (0..words).map(|i| (values[0] >> (32 * i)) as u32).collect()
    } else {
        if map.get(who).is_ok() && values.len() != words {
            return Err(format!(
                "`{who}` is {words} words wide, but {} value(s) were given.\n\
                 Pass one value per word, lowest first. A wide register takes its value \
                 when its highest word is written, so a partial write is refused.",
                values.len()
            ));
        }
        values.iter().map(|&v| v as u32).collect()
    };

    let mut b = Batch::new();
    for (i, &w) in plan.iter().enumerate() {
        b.write(base + 4 * i as u32, w);
    }
    bus.run(&b)?;
    Ok(())
}

/// Formats register words as one hex value, highest word first.
fn show(words: &[u32]) -> String {
    if words.len() == 1 {
        return format!("{:#010x}", words[0]);
    }
    let mut s = String::from("0x");
    for w in words.iter().rev() {
        s.push_str(&format!("{w:08x}"));
    }
    s
}

/// Prints a rate. One word is 4 bytes.
fn rate(what: &str, done: usize, total: std::time::Duration) {
    let secs = total.as_secs_f64();
    println!("{done} {what}s in {secs:.3} s");
    println!(
        "  {:.2} us per {what}",
        total.as_secs_f64() / done as f64 * 1e6
    );
    println!("  {:.0} {what}s/s", done as f64 / secs);
    println!("  {:.2} MB/s", done as f64 * 4.0 / secs / 1e6);
}

/// Reads the window over and over to measure the transport.
///
/// Without a region it reads only `harness_magic`. Its value is known, so
/// corruption shows too, and the DUT is not touched.
///
/// Measuring writes needs a safe target. `harness_magic` is read-only, and a
/// `rw` register is a DUT input, so writing it drives the DUT. Only a region
/// is safe, and its contents are lost, as with `memtest`.
#[allow(clippy::too_many_arguments)]
fn bench(
    bus: &mut Bus,
    map: &RegisterMap,
    bundle: Option<&str>,
    reads: usize,
    repeat: usize,
    both: bool,
    base: Option<u64>,
    size: Option<u64>,
    threads: usize,
) -> Result<(), String> {
    if reads == 0 || repeat == 0 {
        return Err("--reads and --repeat must both be at least 1".into());
    }
    if threads == 0 {
        return Err("--threads has to be at least 1".into());
    }
    // Without a region, one word is read again and again; nothing to split.
    if threads > 1 && bundle.is_none() {
        return Err(format!(
            "--threads sweeps a region, so it needs one named.\n\
             Without one, `bench` only reads `harness_magic`.\n\n\
             Regions here: {}.",
            region_list(map)
        ));
    }
    // Refuse options that would have no effect. A range and writes only
    // apply inside a region.
    if bundle.is_none() && (both || base.is_some() || size.is_some()) {
        return Err(format!(
            "`--both`, `--base` and `--size` work on a region, so name one:\n\n\
             \x20   hio bench <region> --both\n\n\
             Regions here: {}.",
            region_list(map)
        ));
    }
    if let Some(bundle) = bundle {
        let region = map.region(bundle).ok_or_else(|| {
            format!(
                "`{bundle}` is not a region, and only a region can be swept.\n\
                 Writing a `rw` register would drive the DUT, not measure the link.\n\n\
                 Regions here: {}.",
                region_list(map)
            )
        })?;
        return bench_region(
            bus,
            map,
            region,
            repeat,
            base.unwrap_or(0),
            size,
            both,
            threads,
        );
    }
    let total = read_magic(bus, map, reads, repeat)?;
    rate("read", reads * repeat, total);
    Ok(())
}

/// Reads `harness_magic` in `repeat` batches of `reads`, and answers the time
/// the batches took. The value is known, so corruption shows too.
fn read_magic(
    bus: &mut Bus,
    map: &RegisterMap,
    reads: usize,
    repeat: usize,
) -> Result<std::time::Duration, String> {
    let at = offset_of(map, "harness_magic")?;
    let want = map.magic;

    // Discard one run, so the first-time USB and driver cost is not measured.
    {
        let mut b = Batch::new();
        b.replayable();
        for _ in 0..reads.min(16) {
            b.read(at);
        }
        bus.run(&b)?;
    }

    let mut total = std::time::Duration::ZERO;
    for _ in 0..repeat {
        let mut b = Batch::new();
        b.replayable();
        let handles: Vec<_> = (0..reads).map(|_| b.read(at)).collect();
        let start = std::time::Instant::now();
        let got = bus.run(&b)?;
        total += start.elapsed();
        // Check the data too. A fast rate means nothing if the data is corrupt.
        for h in handles {
            if got[h] != want {
                return Err(format!(
                    "the window returned 0x{:08x} where 0x{want:08x} was expected.\n\
                     The transfer is corrupt, so the rate means nothing. Lower --tck-hz \
                     and try again.",
                    got[h]
                ));
            }
        }
    }
    Ok(total)
}

/// Writes a region and reads it back. Writes and reads are reported apart:
/// over PCIe a write is posted and does not wait, and a read is a round trip.
#[allow(clippy::too_many_arguments)]
fn bench_region(
    bus: &mut Bus,
    map: &RegisterMap,
    region: &hns_regs::Region,
    repeat: usize,
    at: u64,
    size: Option<u64>,
    both: bool,
    threads: usize,
) -> Result<(), String> {
    not_held(bus, map, region)?;
    let words = bench_words(region, at, size)?;
    if both {
        println!(
            "writing {words} words into `{}` at 0x{at:x} -- what was there is lost",
            region.name
        );
    } else {
        // A read-only run cannot check the data. Say so, or the rate looks
        // verified.
        println!(
            "reading {words} words of `{}` at 0x{at:x}; the contents are not checked \
             (`--both` writes a known pattern and checks it)",
            region.name
        );
    }
    // Print the thread count next to the rate, so a saved log does not mix
    // it up with a single-thread rate.
    if threads > 1 {
        println!("  with {threads} threads");
    }
    let (wrote, read) = sweep_region(bus, map, region, repeat, at, words, both, threads)?;
    if both {
        rate("write", words * repeat, wrote);
    }
    rate("read", words * repeat, read);
    Ok(())
}

/// How many words `bench` sweeps from `at`: `size`, or a capped default.
fn bench_words(region: &hns_regs::Region, at: u64, size: Option<u64>) -> Result<usize, String> {
    // Count only the entries. Past them a read returns 0 and bumps `oor`,
    // which says nothing about the transport.
    let bytes = region.depth as usize * region.entry_bytes;
    // For a moving window, default to one page. The whole memory would always
    // be refused below for crossing a page.
    let page = (region.size_bytes as u64) - (at % region.size_bytes as u64);
    let all = (bytes as u64).saturating_sub(at);
    // Also cap the default. A 32MB page is millions of words, far more than
    // a rate needs. `--size` still measures exactly what it names.
    let want = size.unwrap_or(if region.is_aperture() {
        page.min(all).min(BENCH_DEFAULT_BYTES)
    } else {
        all.min(BENCH_DEFAULT_BYTES)
    }) as usize;
    let words = hns_host::region::span(region, at, want.div_ceil(4)).map(|_| want / 4)?;
    if words == 0 {
        return Err(format!(
            "0 words to measure. `{}` holds {bytes} bytes; `--size` has to be at least 4.",
            region.name
        ));
    }
    // Do not cross a page of a moving window. The base writes would be
    // measured too. A range inside one page is fine.
    if region.is_aperture()
        && (at % region.size_bytes as u64) + (words as u64 * 4) > region.size_bytes as u64
    {
        return Err(format!(
            "`{}` is a moving window of {} bytes, and this range crosses a page.\n\
             That would also measure the base register writes. Keep --base and --size \
             inside one page.",
            region.name, region.size_bytes
        ));
    }
    Ok(words)
}

/// Sweeps `words` words of a region `repeat` times, and answers the time the
/// writes and the reads took. With `both`, what was written is checked.
#[allow(clippy::too_many_arguments)]
fn sweep_region(
    bus: &mut Bus,
    map: &RegisterMap,
    region: &hns_regs::Region,
    repeat: usize,
    at: u64,
    words: usize,
    both: bool,
    threads: usize,
) -> Result<(std::time::Duration, std::time::Duration), String> {
    let master = bus.master();
    let base = (region.window_base + (at as usize % region.size_bytes)) as u32;
    let value = |i: usize| 0xbe11_0000u32 | i as u32;

    // Discard one run, so the first-time USB and driver cost is not measured.
    {
        let mut b = hns_host::region::batch(region);
        hns_host::region::set_page(&mut b, map, region, at / region.size_bytes as u64, master)?;
        for i in 0..words.min(16) {
            if both {
                b.write(base + 4 * i as u32, value(i));
            } else {
                b.read(base + 4 * i as u32);
            }
        }
        bus.run(&b)?;
    }

    let mut wrote = std::time::Duration::ZERO;
    let mut read = std::time::Duration::ZERO;
    for _ in 0..repeat {
        if both {
            let mut b = hns_host::region::batch(region);
            for i in 0..words {
                b.write(base + 4 * i as u32, value(i));
            }
            let start = std::time::Instant::now();
            bus.run(&b)?;
            wrote += start.elapsed();
        }

        // Only region reads run in parallel. Writes are posted and already
        // fast.
        let got: Vec<u32> = if threads > 1 {
            let mut out = vec![0u32; words];
            let start = std::time::Instant::now();
            bus.read_parallel(base, &mut out, threads)?;
            read += start.elapsed();
            out
        } else {
            let mut b = hns_host::region::batch(region);
            let handles: Vec<_> = (0..words).map(|i| b.read(base + 4 * i as u32)).collect();
            let start = std::time::Instant::now();
            let values = bus.run(&b)?;
            read += start.elapsed();
            handles.into_iter().map(|h| values[h]).collect()
        };

        // What was written must come back; a rate over corrupt data means
        // nothing. A read-only run has nothing to compare with.
        //
        // A value from another word means a wrong address, not a bad
        // transfer. Name it the way `memtest` does.
        for (i, &found) in got.iter().enumerate().filter(|_| both) {
            if found != value(i) {
                let elsewhere = (0..words).find(|&other| value(other) == found);
                let why = match elsewhere {
                    Some(other) => format!(
                        "That value belongs to word {other}: the address goes to the \
                         wrong place, and the data is fine. `memtest {}` checks this alone.",
                        region.name
                    ),
                    None => "The value belongs to no word that was written, so the \
                             transfer itself looks bad. Lower --tck-hz and try again."
                        .to_string(),
                };
                return Err(format!(
                    "word {i} of `{}` reads {:#010x}, but {:#010x} was written.\n\
                     Any rate measured here would be meaningless.\n\n{why}",
                    region.name,
                    found,
                    value(i)
                ));
            }
        }
    }

    Ok((wrote, read))
}

/// How many one-read batches `bench --suite` times.
const SUITE_ROUND_TRIPS: usize = 200;
/// How much of the card's memory the DMA part walks, at most.
const SUITE_DMA_SPAN: u64 = 64 << 20;
/// Descriptors per size, at most. Small ones measure the cost per
/// descriptor, and a thousand is plenty for that.
const SUITE_DMA_MAX_REPS: u64 = 1024;
/// Bytes moved each way to and from the server's host memory.
const SUITE_HOSTMEM_TOTAL: usize = 32 << 20;

/// One measurement of `bench --suite`: `count` operations moving `bytes`.
#[derive(Debug, serde::Serialize)]
struct Measured {
    what: String,
    count: u64,
    bytes: u64,
    secs: f64,
    /// The part of `secs` spent starting descriptors and waiting for them.
    /// The rest is copies the card did not overlap: into the page here, or
    /// to and from the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    card_secs: Option<f64>,
}

impl Measured {
    fn new(what: impl Into<String>, count: usize, bytes: usize, took: std::time::Duration) -> Self {
        Measured {
            what: what.into(),
            count: count as u64,
            bytes: bytes as u64,
            secs: took.as_secs_f64(),
            card_secs: None,
        }
    }

    fn line(&self) -> String {
        let each = self.secs / self.count as f64 * 1e6;
        let mut line = format!(
            "{:<44} {each:>10.2} us each {:>10} MB/s",
            self.what,
            mb_per_s(self.bytes, self.secs)
        );
        if let Some(card) = self.card_secs {
            line += &format!("  (waiting on the card: {:.0}%)", card / self.secs * 100.0);
        }
        line
    }
}

/// A rate with three significant digits or more: JTAG moves well under
/// 1 MB/s, and `0.0` would say nothing.
fn mb_per_s(bytes: u64, secs: f64) -> String {
    let mbs = bytes as f64 / secs / 1e6;
    match mbs {
        m if m < 1.0 => format!("{m:.3}"),
        m if m < 100.0 => format!("{m:.2}"),
        m => format!("{m:.1}"),
    }
}

/// What `bench --suite --json` adds to its file: the measurements, and what
/// they were taken on.
#[derive(Debug, serde::Serialize)]
struct SuiteRecord {
    hio: String,
    /// Seconds since 1970, when the suite finished.
    unix: u64,
    /// The machine this `hio` ran on. Through `hio serve`, the board is on
    /// the server's.
    host: Option<String>,
    cpu: Option<String>,
    transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tck_hz: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    dut: String,
    target: Option<String>,
    map_hash: u32,
    results: Vec<Measured>,
    /// What was not measured, and why.
    skipped: Vec<String>,
}

/// The measurements so far. Each is printed as it is taken, so a slow
/// transport shows progress.
#[derive(Default)]
struct Suite {
    results: Vec<Measured>,
    skipped: Vec<String>,
}

impl Suite {
    fn add(&mut self, m: Measured) {
        println!("{}", m.line());
        self.results.push(m);
    }

    fn skip(&mut self, why: String) {
        println!("skipped: {why}");
        self.skipped.push(why);
    }
}

/// Measures everything this design and this transport can do, one after
/// another (`bench --suite`).
fn bench_suite(
    bus: &mut Bus,
    map: &RegisterMap,
    cli: &Cli,
    json: Option<&std::path::Path>,
) -> Result<(), String> {
    let first_line = |path: &str, key: Option<&str>| -> Option<String> {
        let text = std::fs::read_to_string(path).ok()?;
        let line = match key {
            Some(key) => {
                text.lines()
                    .find(|l| l.starts_with(key))?
                    .split_once(':')?
                    .1
            }
            None => text.lines().next()?,
        };
        Some(line.trim().to_string())
    };
    let transport = match &*bus {
        Bus::Jtag(_) => "jtag".to_string(),
        Bus::Pcie(_) => "pcie".to_string(),
        Bus::Net(link) if link.info().kind == "sim" => "serve, sim".to_string(),
        Bus::Net(link) => format!("serve, {}", link.info().master),
    };
    // The real TCK, which the divisor rounds down from the one asked for.
    let tck_hz = match bus {
        Bus::Jtag(_) => resolve_probe(cli)
            .ok()
            .map(|cfg| hns_host::mpsse::tck_hz(hns_host::mpsse::tck_divisor(cfg.max_tck_hz))),
        _ => None,
    };
    let link = match (&*bus, &map.pcie) {
        (Bus::Pcie(_), Some(pcie)) => find_bdf(cli, pcie).ok().and_then(|bdf| {
            let at = format!("/sys/bus/pci/devices/{bdf}");
            let speed = first_line(&format!("{at}/current_link_speed"), None)?;
            let width = first_line(&format!("{at}/current_link_width"), None)?;
            Some(format!("{speed} x{width}"))
        }),
        _ => None,
    };
    let mut record = SuiteRecord {
        hio: env!("HNS_VERSION").to_string(),
        unix: 0,
        host: first_line("/proc/sys/kernel/hostname", None),
        cpu: first_line("/proc/cpuinfo", Some("model name")),
        transport,
        tck_hz,
        link,
        dut: map.dut.clone(),
        target: map.target.clone(),
        map_hash: map.map_hash,
        results: Vec::new(),
        skipped: Vec::new(),
    };
    println!(
        "hio {} on {}, over {}{}{}",
        record.hio,
        record.host.as_deref().unwrap_or("this machine"),
        record.transport,
        record
            .tck_hz
            .map(|hz| format!(" at {:.3} MHz TCK", hz as f64 / 1e6))
            .unwrap_or_default(),
        record
            .link
            .as_deref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default(),
    );
    println!(
        "{} on {}, map {:#010x}; what is in the memories is lost",
        record.dut,
        record.target.as_deref().unwrap_or("a board"),
        record.map_hash
    );

    let mut suite = Suite::default();
    let took = read_magic(bus, map, 1, SUITE_ROUND_TRIPS)?;
    suite.add(Measured::new(
        "window: one read per batch",
        SUITE_ROUND_TRIPS,
        SUITE_ROUND_TRIPS * 4,
        took,
    ));
    let took = read_magic(bus, map, 1000, 10)?;
    suite.add(Measured::new(
        "window: reads, 1000 per batch",
        10_000,
        40_000,
        took,
    ));

    for region in map
        .regions
        .iter()
        .filter(|r| r.kind.as_deref() == Some("memory"))
    {
        not_held(bus, map, region)?;
        let words = bench_words(region, 0, None)?;
        let n = words * 10;
        let (wrote, read) = sweep_region(bus, map, region, 10, 0, words, true, 1)?;
        suite.add(Measured::new(
            format!("{}: window writes", region.name),
            n,
            n * 4,
            wrote,
        ));
        suite.add(Measured::new(
            format!("{}: window reads", region.name),
            n,
            n * 4,
            read,
        ));
        // Only a BAR reads in parallel; through a server the reads go one
        // batch at a time.
        if matches!(bus, Bus::Pcie(_)) {
            let (_, read) = sweep_region(bus, map, region, 10, 0, words, true, 4)?;
            suite.add(Measured::new(
                format!("{}: window reads, 4 threads", region.name),
                n,
                n * 4,
                read,
            ));
        }
    }

    suite_dma(bus, map, cli, &mut suite)?;
    suite_hostmem(bus, map, cli, &mut suite)?;

    let Some(path) = json else {
        return Ok(());
    };
    record.unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    record.results = suite.results;
    record.skipped = suite.skipped;
    let line = serde_json::to_string(&record).map_err(|e| e.to_string())?;
    use std::io::Write;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| writeln!(f, "{line}"))
        .map_err(|e| format!("cannot add the record to {}: {e}", path.display()))?;
    println!("added to {}", path.display());
    Ok(())
}

/// The card's DMA engine, both ways, at a few descriptor sizes.
fn suite_dma(bus: &mut Bus, map: &RegisterMap, cli: &Cli, suite: &mut Suite) -> Result<(), String> {
    if map.get("dma_base").is_err() {
        suite.skip("card DMA: the design has no `dma_*` registers".to_string());
        return Ok(());
    }
    if bus.master() != "pcie" {
        suite.skip("card DMA: the window is not reached over PCIe".to_string());
        return Ok(());
    }
    let Some(bundle) = map.pcie.as_ref().and_then(|p| p.requester.clone()) else {
        suite.skip(
            "card DMA: regs.json does not say which memory the card reaches; generate it again"
                .to_string(),
        );
        return Ok(());
    };
    let region = map
        .region(&bundle)
        .ok_or_else(|| format!("the card reaches `{bundle}`, but it is not a region."))?;
    let mut mover = Mover::new(bus, map, cli)?;
    let result = suite_dma_sizes(bus, map, &mut mover, region, suite);
    close_mover(Some(mover), bus, map, result)
}

fn suite_dma_sizes(
    bus: &mut Bus,
    map: &RegisterMap,
    mover: &mut Mover,
    region: &hns_regs::Region,
    suite: &mut Suite,
) -> Result<(), String> {
    let memory = region
        .total_bytes
        .unwrap_or(region.depth * region.entry_bytes as u64);
    let span = memory.min(SUITE_DMA_SPAN);
    let mut sizes = vec![4096, 64 * 1024, mover.chunk];
    sizes.retain(|&size| size <= mover.chunk && size as u64 <= span);
    sizes.dedup();
    for (seed, size) in sizes.into_iter().enumerate() {
        let reps = (span / size as u64).clamp(1, SUITE_DMA_MAX_REPS) as usize;
        let pattern = suite_pattern(size, seed as u64 + 1);
        // The first 8 bytes say which descriptor it was, so one landing at
        // the wrong address shows.
        let tag = |i: usize| (i as u64).to_le_bytes();

        let fired = mover.fired;
        let start = std::time::Instant::now();
        for i in 0..reps {
            mover.send(bus, map, (i * size) as u64, size, |page| {
                page.copy_from_slice(&pattern);
                page[..8].copy_from_slice(&tag(i));
            })?;
        }
        mover.drain(bus, map)?;
        let mut m = Measured::new(
            format!("card DMA to the card, {} each", size_str(size as u64)),
            reps,
            reps * size,
            start.elapsed(),
        );
        m.card_secs = Some((mover.fired - fired).as_secs_f64());
        suite.add(m);

        let fired = mover.fired;
        let mut took = std::time::Duration::ZERO;
        for i in 0..reps {
            let start = std::time::Instant::now();
            let next = (i + 1 < reps).then_some(((i + 1) * size) as u64);
            let got = mover.fetch(bus, map, (i * size) as u64, size, next)?;
            took += start.elapsed();
            if got[..8] != tag(i) || got[8..] != pattern[8..] {
                return Err(format!(
                    "{} at 0x{:x} did not read back as written, so its rate means nothing.\n\
                     `memtest {} --dma` checks this alone.",
                    size_str(size as u64),
                    i * size,
                    region.name
                ));
            }
        }
        let mut m = Measured::new(
            format!("card DMA to the host, {} each", size_str(size as u64)),
            reps,
            reps * size,
            took,
        );
        m.card_secs = Some((mover.fired - fired).as_secs_f64());
        suite.add(m);
    }
    mover.report_losses(bus, map)
}

/// Copies to and from the server's host memory, through `hio serve`. Here a
/// page is plain memory, and a copy says nothing about the board.
fn suite_hostmem(
    bus: &mut Bus,
    map: &RegisterMap,
    cli: &Cli,
    suite: &mut Suite,
) -> Result<(), String> {
    let mut names: Vec<String> = map
        .registers
        .iter()
        .filter(|r| r.role.as_deref() == Some("host_aperture"))
        .filter_map(|r| r.bundle.clone())
        .collect();
    if map.get("dma_base").is_ok() {
        names.push(GATE.to_string());
    }
    if names.is_empty() {
        return Ok(());
    }
    if !matches!(bus, Bus::Net(_)) || bus.master() != "pcie" {
        suite.skip(
            "host memory: measured only through `hio serve` over PCIe (a page here is plain \
             memory)"
                .to_string(),
        );
        return Ok(());
    }
    let mut pages = HostPages::default();
    let result = (|| -> Result<(), String> {
        for (seed, name) in names.iter().enumerate() {
            let (size, _) = pages.attach(cli, bus, map, name)?;
            let len = pages.reach(bus, map, name)?.min(size) as usize;
            let reps = (SUITE_HOSTMEM_TOTAL / len).clamp(1, 1000);
            let data = suite_pattern(len, 100 + seed as u64);

            let start = std::time::Instant::now();
            for _ in 0..reps {
                pages.write(bus, map, name, 0, &data)?;
            }
            suite.add(Measured::new(
                format!(
                    "host memory `{name}`: writes, {} each",
                    size_str(len as u64)
                ),
                reps,
                reps * len,
                start.elapsed(),
            ));

            let start = std::time::Instant::now();
            let mut got = Vec::new();
            for _ in 0..reps {
                got = pages.read(bus, map, name, 0, len as u64)?;
            }
            suite.add(Measured::new(
                format!("host memory `{name}`: reads, {} each", size_str(len as u64)),
                reps,
                reps * len,
                start.elapsed(),
            ));
            if got != data {
                return Err(format!(
                    "the server's page for `{name}` did not read back as written, so the \
                     rates mean nothing."
                ));
            }
            pages.release(bus, map, name)?;
        }
        Ok(())
    })();
    let closed = pages.close(bus, map);
    result.and(closed)
}

/// `len` bytes that do not repeat, from `seed` (xorshift).
fn suite_pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Finds the register of a bundle with the given `role`.
fn role_of<'a>(map: &'a RegisterMap, bundle: &str, role: &str) -> Option<&'a hns_regs::Register> {
    map.registers
        .iter()
        .find(|r| r.bundle.as_deref() == Some(bundle) && r.role.as_deref() == Some(role))
}

/// Progress of a long test. Without it, "stuck" and "slow" look the same.
///
/// One line every 10 seconds. Nothing for a small total.
struct Progress {
    started: std::time::Instant,
    noted: std::time::Instant,
    total: usize,
    on: bool,
    what: &'static str,
}

impl Progress {
    fn new(total: usize, what: &'static str) -> Self {
        let now = std::time::Instant::now();
        Self {
            started: now,
            noted: now,
            total,
            on: total > PROGRESS_ABOVE,
            what,
        }
    }

    fn at(&mut self, done: usize, note: &str) {
        if !self.on || self.noted.elapsed().as_secs() < 10 {
            return;
        }
        self.noted = std::time::Instant::now();
        let frac = done as f64 / self.total.max(1) as f64;
        let left = self.started.elapsed().as_secs_f64() * (1.0 - frac) / frac.max(1e-9);
        println!(
            "  {}: {:.1}% ({done} of {}), about {:.0} s left{note}",
            self.what,
            frac * 100.0,
            self.total,
            left
        );
    }

    fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

/// The test value for an entry and word. The same seed gives the same value,
/// so the writer and the checker need no table.
fn pattern(seed: u32, entry: usize, word: usize) -> u32 {
    // Like splitmix32. The only need: neighbouring entries get unlike values.
    let mut x =
        seed ^ (entry as u32).wrapping_mul(0x9e37_79b9) ^ (word as u32).wrapping_mul(0x85eb_ca6b);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// Writes a range and reads it back.
///
/// Unlike `load --verify`, it chooses the data. File contents are biased
/// (many zeros, repeated words) and hide wiring mistakes. A value derived from
/// entry and word always shows a swap with a neighbouring entry or word.
#[allow(clippy::too_many_arguments)]
fn memtest(
    bus: &mut Bus,
    map: &RegisterMap,
    cli: &Cli,
    bundle: &str,
    base: u64,
    size: Option<u64>,
    seed: u32,
    threads: Option<usize>,
    pio: bool,
    dma: bool,
) -> Result<(), String> {
    let master = bus.master();
    let port = mem_port(map, bundle)?;
    if let MemPort::Region(region) = &port {
        not_held(bus, map, region)?;
    }
    let depth = port.depth();
    let words_per_entry = port.words();
    let entry_bytes = port.entry_bytes();

    // Take the range in bytes, like `hio read <bundle> <off>` and
    // `bench --base`, and convert to entries here.
    if !base.is_multiple_of(entry_bytes as u64) {
        return Err(format!(
            "0x{base:x} is not the start of an entry. `{bundle}` holds {entry_bytes} bytes \
             per entry.\nUse 0x{:x} for the entry it falls in.",
            base - base % entry_bytes as u64
        ));
    }
    let bytes = depth * entry_bytes;
    let all = (bytes as u64).saturating_sub(base);
    // Do not start a full test silently. Testing all of it is right (the
    // upper row and bank pins move only then), but 256MB over JTAG takes
    // nearly an hour. Make the user choose.
    if size.is_none() && all > ASK_SIZE_ABOVE {
        return Err(format!(
            "`{bundle}` holds {bytes} bytes ({depth} entries), so say how much to test.\n\
             All of it takes minutes over PCIe and about an hour per 256MB over JTAG. \
             Use `--size 64k` for a quick check, or `--size {all}` for the whole memory \
             (this tests the upper address, bank and bank-group pins)."
        ));
    }
    let want = size.unwrap_or(all);
    if !want.is_multiple_of(entry_bytes as u64) {
        return Err(format!(
            "{want} bytes is not a whole number of entries. `{bundle}` holds {entry_bytes} \
             bytes per entry."
        ));
    }
    let from = base as usize / entry_bytes;
    let to = from + want as usize / entry_bytes;
    if want == 0 || to > depth {
        return Err(format!(
            "0x{base:x} + {want} bytes does not fit `{bundle}`, which holds {bytes} bytes \
             ({depth} entries of {entry_bytes})."
        ));
    }

    let indirect = matches!(port, MemPort::Indirect { .. });

    // The size chooses the route. The card is far faster, but taking a huge
    // page costs time, so small sizes finish sooner through the window. The
    // write and the read back use the same route: one setup, and results do
    // not mix with window-only runs.
    let asked = match (pio, dma) {
        (true, _) => Some(false),
        (_, true) => Some(true),
        // `--threads` applies only to the window, so it must not be ignored.
        _ if threads.is_some() => Some(false),
        _ => None,
    };
    let chosen = route(
        map, master, "memtest", bundle, &port, want, DMA_ABOVE, asked,
    )?;
    let mut mover = open_route(bus, map, cli, chosen)?;
    let result = (|| -> Result<(), String> {
        let per_descriptor = mover.as_ref().map(|m| m.chunk / entry_bytes);

        let mut writing = Progress::new(to - from, "writing");
        if let (Some(mover), Some(per)) = (&mut mover, per_descriptor) {
            for a in (from..to).step_by(per) {
                let b_end = (a + per).min(to);
                let at = a as u64 * entry_bytes as u64;
                mover.send(bus, map, at, (b_end - a) * entry_bytes, |page| {
                    for e in a..b_end {
                        for w in 0..words_per_entry {
                            let byte = (e - a) * entry_bytes + w * 4;
                            page[byte..byte + 4]
                                .copy_from_slice(&pattern(seed, e, w).to_le_bytes());
                        }
                    }
                })?;
                writing.at(b_end - from, "");
            }
            mover.drain(bus, map)?;
        } else {
            // Entries can be batched. Split at moving-window pages: the window
            // shows one page at a time.
            for (a, b_end) in entry_groups(&port, from, to) {
                let mut b = mem_batch(&port);
                set_mem_page(&mut b, map, &port, a, master)?;
                if let MemPort::Indirect { maddr, .. } = &port {
                    b.write(maddr.offset as u32, a as u32);
                }
                for e in a..b_end {
                    for w in 0..words_per_entry {
                        b.write(word_at(&port, e, w), pattern(seed, e, w));
                    }
                }
                bus.run(&b)?;
                writing.at(b_end - from, "");
            }
        }
        let wrote_secs = writing.elapsed();

        // Read back. A region is grouped by page, like the writes. One round trip
        // per entry would make a full test (2GB = 540 million entries) far too
        // slow. An indirect port cannot be grouped: each entry needs `maddr` set.
        let groups: Vec<(usize, usize)> = if let Some(per) = per_descriptor {
            (from..to)
                .step_by(per)
                .map(|a| (a, (a + per).min(to)))
                .collect()
        } else if indirect {
            (from..to).map(|e| (e, e + 1)).collect()
        } else {
            entry_groups(&port, from, to)
        };

        // Parallel reads need PCIe and contiguous addresses. An indirect port
        // needs `maddr` set per entry, so it cannot run in parallel.
        let threads = threads.unwrap_or(if master == "pcie" { MEMTEST_THREADS } else { 1 });
        let spread = mover.is_none()
            && threads > 1
            && !indirect
            && port.entry_bytes() == words_per_entry * 4;
        // Always name the route in the result line. Otherwise a saved time does
        // not say what was measured.
        let window = if spread {
            format!("through the window, {threads} threads")
        } else if threads > 1 && !indirect {
            // No region is non-contiguous today. If one appears, say why it is slow.
            format!(
                "through the window, one at a time: the entries of `{bundle}` are not contiguous"
            )
        } else if threads > 1 && indirect {
            format!(
                "through the window, one at a time: `{bundle}` is an indirect port, so each \
             entry needs its own address write"
            )
        } else {
            "through the window".to_string()
        };

        let mut bad = 0usize;
        let mut shown = 0usize;
        // Suspect address bits: set when a value from another address comes back.
        let mut suspect = 0u64;
        // Ranges that still hold the poison. This matters only with the DMA
        // engine: the memory was not wrong, the card never wrote these bytes here.
        let poison = u32::from_le_bytes([POISON; 4]);
        let mut undelivered = 0usize;
        let mut unwritten: Vec<(u64, u64)> = Vec::new();
        let mut reading = Progress::new(to - from, "reading back");
        for (g, &(a, b_end)) in groups.iter().enumerate() {
            let got: Vec<u32> = if let Some(mover) = &mut mover {
                let bytes = (b_end - a) * entry_bytes;
                // Only a group of the same size can follow on the other half.
                let next = groups
                    .get(g + 1)
                    .filter(|&&(na, nb)| nb - na == b_end - a)
                    .map(|&(na, _)| na as u64 * entry_bytes as u64);
                let landed = mover.fetch(bus, map, a as u64 * entry_bytes as u64, bytes, next)?;
                let (words, _) = landed.as_chunks::<4>();
                words.iter().copied().map(u32::from_le_bytes).collect()
            } else if spread {
                // Set the page and confirm it before the parallel reads. The base
                // write is posted, and a read from another core may pass it and
                // read the wrong page. Reading one word back proves the device
                // has handled the write (PCIe ordering). Only then start threads.
                let mut b = mem_batch(&port);
                set_mem_page(&mut b, map, &port, a, master)?;
                bus.run(&b)?;
                let at = word_at(&port, a, 0);
                bus.read32(at)?;

                let mut out = vec![0u32; (b_end - a) * words_per_entry];
                bus.read_parallel(at, &mut out, threads)?;
                out
            } else {
                let mut b = mem_batch(&port);
                set_mem_page(&mut b, map, &port, a, master)?;
                if let MemPort::Indirect { maddr, .. } = &port {
                    b.write(maddr.offset as u32, a as u32);
                }
                let mut hs = Vec::with_capacity((b_end - a) * words_per_entry);
                for e in a..b_end {
                    for w in 0..words_per_entry {
                        hs.push(b.read(word_at(&port, e, w)));
                    }
                }
                let values = bus.run(&b)?;
                hs.into_iter().map(|h| values[h]).collect()
            };
            for (i, &found) in got.iter().enumerate() {
                let e = a + i / words_per_entry;
                let w = i % words_per_entry;
                let want = pattern(seed, e, w);
                if found == want {
                    continue;
                }
                bad += 1;
                let at = e as u64 * entry_bytes as u64 + w as u64 * 4;
                if mover.is_some() && found == poison {
                    undelivered += 1;
                    match unwritten.last_mut() {
                        Some((_, end)) if *end == at => *end = at + 4,
                        _ => unwritten.push((at, at + 4)),
                    }
                    continue;
                }
                // There may be many bad words (a whole address range can be
                // dead). Print the first few addresses and count the rest.
                if shown < SHOW_BAD {
                    shown += 1;
                    match alias_of(seed, e, w, found, depth, words_per_entry) {
                        Some((oe, ow, bit)) => {
                            suspect |= 1u64 << bit;
                            let other = oe as u64 * entry_bytes as u64 + ow as u64 * 4;
                            println!(
                                "0x{at:x}: read {found:#010x}, wrote {want:#010x}; \
                             that value belongs to 0x{other:x} (address bit {bit})"
                            );
                        }
                        None => println!("0x{at:x}: read {found:#010x}, wrote {want:#010x}"),
                    }
                }
            }
            reading.at(
                b_end - from,
                &if bad > 0 {
                    format!(", {bad} bad so far")
                } else {
                    String::new()
                },
            );
        }

        let words = (to - from) * words_per_entry;
        let took = reading.elapsed();
        // Always print the rate when the DMA engine moved the data. It is what
        // compares with the window (702 s for 2GB), and a fast run falls under
        // the 10 s threshold below.
        let bytes = (to - from) * entry_bytes;
        let rate = |secs: f64| bytes as f64 / secs / 1e6;
        let how = if mover.is_some() {
            format!(
                "by the card: wrote {:.0} MB/s, read back {:.0} MB/s",
                rate(wrote_secs),
                rate(took)
            )
        } else {
            window
        };
        if let Some(mover) = &mut mover {
            mover.report_losses(bus, map)?;
        }
        let total = wrote_secs + took;
        let secs = if total >= 10.0 {
            format!(", {total:.0} s")
        } else {
            String::new()
        };
        if bad == 0 {
            println!(
                "{} entries, {words} words: all read back as written ({how}{secs})",
                to - from
            );
            Ok(())
        } else {
            // Give details only on failure. The TLP sizes help when the DMA
            // engine path is in doubt.
            match &mover {
                Some(mover) => println!(
                    "moved by the card, {} bytes per descriptor: wrote {:.0} MB/s in {}-byte read \
                 requests, read back {:.0} MB/s in {}-byte TLPs{secs}",
                    mover.chunk,
                    rate(wrote_secs),
                    tlp_bytes(bus, map, "dma_mrrs")?,
                    rate(took),
                    tlp_bytes(bus, map, "dma_mps")?
                ),
                None => println!("read back {how}{secs}"),
            }
            let wrong = bad - undelivered;
            if shown < wrong {
                println!("... and {} more", wrong - shown);
            }
            if !unwritten.is_empty() {
                let listed: Vec<String> = unwritten
                    .iter()
                    .take(SHOW_BAD)
                    .map(|(a, b)| format!("0x{a:x}..0x{b:x} ({} bytes)", b - a))
                    .collect();
                println!(
                    "never written back by the card: {}{}",
                    listed.join(", "),
                    if unwritten.len() > SHOW_BAD {
                        format!(", and {} more", unwritten.len() - SHOW_BAD)
                    } else {
                        String::new()
                    }
                );
            }
            // If words only failed to arrive, do not blame the memory. The poison
            // is still there, so the path from the card to this machine failed.
            if wrong == 0 {
                return Err(format!(
                    "{bad} of {words} words never came back: the card did not write them into \
                 this machine.\n\
                 The problem is the path from the card to this machine, not the memory. \
                 Run the same range with --pio to check the memory itself."
                ));
            }
            if suspect != 0 {
                let bits: Vec<String> = (0..64)
                    .filter(|i| suspect & (1u64 << i) != 0)
                    .map(|i| i.to_string())
                    .collect();
                println!(
                    "address bits that came back holding another word: {}",
                    bits.join(", ")
                );
            }
            Err(format!(
                "{wrong} of {words} words came back wrong{}.\n\
             Each address gets its own pattern. A value from another address points at \
             the address wiring, not the storage.",
                if undelivered > 0 {
                    format!(", and {undelivered} more never came back from the card")
                } else {
                    String::new()
                }
            ))
        }
    })();
    close_mover(mover, bus, map, result)
}

/// Finds which address a read value belongs to, trying only addresses one bit
/// away.
///
/// A full search would try hundreds of millions of candidates. A dead or
/// shorted address line maps to an address one bit away, so this catches
/// nearly all real faults. Returns the other entry and word, and the bit.
fn alias_of(
    seed: u32,
    e: usize,
    w: usize,
    got: u32,
    depth: usize,
    words: usize,
) -> Option<(usize, usize, u32)> {
    let entry_bits = usize::BITS - depth.saturating_sub(1).leading_zeros();
    let word_bits = usize::BITS - words.saturating_sub(1).leading_zeros();
    // Word bits are low and entry bits above them, as in the address. "Bit 3"
    // must mean bit 3 of the DUT address.
    for i in 0..word_bits {
        let ow = w ^ (1usize << i);
        if ow < words && pattern(seed, e, ow) == got {
            return Some((e, ow, i));
        }
    }
    for i in 0..entry_bits {
        let oe = e ^ (1usize << i);
        if oe < depth && pattern(seed, oe, w) == got {
            return Some((oe, w, i + word_bits));
        }
    }
    None
}

/// Takes the pieces to load from an ELF's program headers.
///
/// It uses `p_paddr`, where a loader really places a segment; `p_vaddr` is the
/// view through the MMU. The harness window is physical memory.
fn elf_pieces(raw: &[u8], base: Option<u64>, entry_bytes: usize) -> Result<Vec<Piece>, String> {
    let Some(base) = base else {
        return Err(
            "an ELF says where its segments go, but not where this memory starts in the \
             DUT's address space.\n\
             Set `dut_base` on the bundle in Harness.toml and generate again, or pass --base \
             with that address (for example --base 0x80000000). There is no other default: \
             a wrong guess puts the program in the wrong place."
                .to_string(),
        );
    };
    let elf = hns_host::elf::Elf::parse(raw)?;

    let mut out = Vec::new();
    for segment in elf.segments.into_iter().filter(|s| !s.bytes.is_empty()) {
        let paddr = segment.paddr;
        if paddr < base {
            return Err(format!(
                "a segment goes to {paddr:#x}, which is below the memory's base {base:#x}.\n\
                 Either --base is wrong, or this ELF is not for this memory."
            ));
        }
        let off = (paddr - base) as usize;
        if !off.is_multiple_of(entry_bytes) {
            return Err(format!(
                "a segment goes to {paddr:#x}, which is {} bytes into an entry.\n\
                 The window addresses whole entries of {entry_bytes} bytes. Link the \
                 program so its sections align.",
                off % entry_bytes
            ));
        }
        out.push(Piece {
            entry: off / entry_bytes,
            addr: Some(paddr),
            bytes: segment.bytes,
        });
    }
    if out.is_empty() {
        return Err("this ELF cannot be read: it has no loadable segments".to_string());
    }
    Ok(out)
}

/// One piece to load into memory.
struct Piece {
    /// The first entry it goes to.
    entry: usize,
    /// The DUT address, known only for an ELF. Printed so a wrong `--base`
    /// shows.
    addr: Option<u64>,
    bytes: Vec<u8>,
}

/// Loads a file into a memory bundle.
///
/// It writes whole entries. `mdata` is a holding register as wide as an
/// entry. Writing its highest word commits the entry and advances the
/// address, so `maddr` is set only for the first entry. The entry size comes
/// from `words` in `regs.json`; writing one word per entry by hand is an easy
/// mistake.
#[allow(clippy::too_many_arguments)]
fn load(
    bus: &mut Bus,
    map: &RegisterMap,
    cli: &Cli,
    bundle: &str,
    file: &PathBuf,
    at: usize,
    base: Option<u64>,
    verify: bool,
    pio: bool,
    dma: bool,
) -> Result<(), String> {
    // A region and an indirect port load the same way; only the access differs.
    let port = mem_port(map, bundle)?;
    if let MemPort::Region(region) = &port {
        not_held(bus, map, region)?;
    }
    let depth = port.depth();
    let entry_bytes = port.entry_bytes();
    let raw = std::fs::read(file).map_err(|e| read_error(file, e))?;

    let pieces = if hns_host::elf::Elf::looks_like(&raw) {
        // `--base` wins: it is there for a DUT that moves addresses itself.
        let base = base.or_else(|| map.dut_base.get(bundle).copied());
        elf_pieces(&raw, base, entry_bytes)?
    } else {
        if base.is_some() {
            eprintln!("warning: --base only means something for an ELF; ignoring it");
        }
        vec![Piece {
            entry: at,
            addr: None,
            bytes: raw,
        }]
    };

    for p in &pieces {
        let entries = p.bytes.len().div_ceil(entry_bytes);
        if p.entry + entries > depth {
            return Err(format!(
                "the file needs entries {}..{} of `{bundle}`, which is {depth} deep.\n\
                 Each entry is {entry_bytes} bytes ({} words of the window), so {} bytes do \
                 not fit. Widen the memory in Harness.toml, or load less.",
                p.entry,
                p.entry + entries,
                port.words(),
                p.bytes.len()
            ));
        }
    }

    // The size chooses the route, as in `memtest`. With --verify the data is
    // also read back, and window reads are slow, so the card takes over sooner.
    let bytes: u64 = pieces.iter().map(|p| p.bytes.len() as u64).sum();
    let above = if verify { DMA_ABOVE } else { DMA_WRITE_ABOVE };
    let asked = match (pio, dma) {
        (true, _) => Some(false),
        (_, true) => Some(true),
        _ => None,
    };
    let chosen = route(
        map,
        bus.master(),
        "load",
        bundle,
        &port,
        bytes,
        above,
        asked,
    )?;
    let mut mover = open_route(bus, map, cli, chosen)?;
    let result = (|| -> Result<(), String> {
        let mut total = 0usize;
        // Time only the transfer. With `time hio load`, process start and `sudo`
        // dominate: a measured 54ms for 1KB was almost all fixed cost.
        let started = std::time::Instant::now();
        for p in &pieces {
            match &mut mover {
                Some(mover) => send_piece(bus, map, mover, &port, p)?,
                None => write_entries(bus, map, &port, p)?,
            }
            total += p.bytes.len();
            // Print the address too, so a wrong `--base` shows.
            match p.addr {
                Some(a) => println!(
                    "  {a:#012x} -> entry {:>6} .. {:<6}  {} bytes",
                    p.entry,
                    p.entry + p.bytes.len().div_ceil(entry_bytes),
                    p.bytes.len()
                ),
                None => println!(
                    "  entry {:>6} .. {:<6}  {} bytes",
                    p.entry,
                    p.entry + p.bytes.len().div_ceil(entry_bytes),
                    p.bytes.len()
                ),
            }
        }
        if let Some(mover) = &mut mover {
            mover.drain(bus, map)?;
        }
        let took = started.elapsed().as_secs_f64();
        // Route and rate on one line. For the window, also the time per word,
        // which compares with `bench`'s time per write.
        let mbps = total as f64 / took / 1e6;
        let how = if mover.is_some() {
            format!("by the card, {mbps:.0} MB/s")
        } else {
            format!(
                "through the window, {:.2} us per word, {mbps:.1} MB/s",
                took / (total / 4).max(1) as f64 * 1e6
            )
        };
        println!("loaded {total} bytes into {bundle} ({how})");

        // Report losses before verifying, so they show before a verify failure.
        if let Some(mover) = &mut mover {
            mover.report_losses(bus, map)?;
        }
        if verify {
            for p in &pieces {
                match &mut mover {
                    Some(mover) => check_piece(bus, map, mover, &port, p)?,
                    None => check_entries(bus, map, &port, p)?,
                }
            }
            if let Some(mover) = &mut mover {
                mover.report_losses(bus, map)?;
            }
            println!("verified: what is in the memory is what was in the file");
        }
        Ok(())
    })();
    close_mover(mover, bus, map, result)
}

/// The size of a piece, rounded up to whole entries. The last entry is padded
/// with 0, the same as a window write (`entry_words`).
fn piece_span(port: &MemPort, p: &Piece) -> usize {
    p.bytes.len().div_ceil(port.entry_bytes()) * port.entry_bytes()
}

/// Splits a piece into descriptor-sized parts: `(offset in piece, length)`.
fn piece_chunks(port: &MemPort, p: &Piece, chunk: usize) -> Vec<(usize, usize)> {
    let entry_bytes = port.entry_bytes();
    let per = (chunk / entry_bytes).max(1) * entry_bytes;
    let span = piece_span(port, p);
    (0..span)
        .step_by(per)
        .map(|off| (off, per.min(span - off)))
        .collect()
}

/// Copies `len` bytes of a piece from `off`. Bytes past the file are 0.
fn piece_bytes(p: &Piece, off: usize, len: usize, out: &mut [u8]) {
    let have = p.bytes.get(off..).unwrap_or(&[]);
    let n = have.len().min(len);
    out[..n].copy_from_slice(&have[..n]);
    out[n..len].fill(0);
}

/// Has the card write one piece. The DMA engine version of `write_entries`.
fn send_piece(
    bus: &mut Bus,
    map: &RegisterMap,
    mover: &mut Mover,
    port: &MemPort,
    p: &Piece,
) -> Result<(), String> {
    let first = (p.entry * port.entry_bytes()) as u64;
    for (off, len) in piece_chunks(port, p, mover.chunk) {
        mover.send(bus, map, first + off as u64, len, |page| {
            piece_bytes(p, off, len, page)
        })?;
    }
    Ok(())
}

/// Reads one piece back and compares it. The DMA engine version of
/// `check_entries`, with the same error.
fn check_piece(
    bus: &mut Bus,
    map: &RegisterMap,
    mover: &mut Mover,
    port: &MemPort,
    p: &Piece,
) -> Result<(), String> {
    let entry_bytes = port.entry_bytes();
    let first = (p.entry * entry_bytes) as u64;
    let mut want = Vec::new();
    let chunks = piece_chunks(port, p, mover.chunk);
    for (k, &(off, len)) in chunks.iter().enumerate() {
        want.resize(len, 0);
        piece_bytes(p, off, len, &mut want);
        // Only a part of the same size can follow on the other half.
        let next = chunks
            .get(k + 1)
            .filter(|&&(_, l)| l == len)
            .map(|&(o, _)| first + o as u64);
        let got = mover.fetch(bus, map, first + off as u64, len, next)?;
        let Some(word) = (0..len / 4).find(|w| got[w * 4..w * 4 + 4] != want[w * 4..w * 4 + 4])
        else {
            continue;
        };
        let byte = off + word * 4;
        let value = |b: &[u8]| u32::from_le_bytes(b[word * 4..word * 4 + 4].try_into().unwrap());
        return Err(format!(
            "entry {} word {} reads {:#010x}, but the file has {:#010x}.\n\
             The memory does not hold what was written. Check the depth and the \
             entry width against Harness.toml.",
            p.entry + byte / entry_bytes,
            (byte % entry_bytes) / 4,
            value(got),
            value(&want)
        ));
    }
    Ok(())
}

fn missing_memory(map: &RegisterMap, bundle: &str, what: &str) -> String {
    let names: Vec<&str> = {
        let mut v: Vec<&str> = map
            .registers
            .iter()
            .filter(|r| r.role.as_deref() == Some("mdata"))
            .filter_map(|r| r.bundle.as_deref())
            .collect();
        v.dedup();
        // List regions too. They have no `mdata`, but they can be loaded.
        v.extend(map.regions.iter().map(|region| region.name.as_str()));
        v
    };
    format!(
        "`{bundle}` has no `{what}` register and is not a region, so a file cannot be \
         loaded into it.\n\
         Loading needs a bundle backed by `bram` or `bram_preload`. Bundles that have one \
         here: {}.",
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    )
}

/// How a memory is reached. An indirect port and a region differ only in
/// access.
///
/// `load` means "place from entry N on", whatever the access. Keeping the
/// access here means every memory command works on both kinds.
enum MemPort<'a> {
    /// An address and a data register. Writing the highest word of `mdata`
    /// commits the entry.
    Indirect {
        maddr: &'a hns_regs::Register,
        mdata: &'a hns_regs::Register,
        depth: usize,
    },
    /// A contiguous range of the window. The address is part of each access.
    Region(&'a hns_regs::Region),
}

impl MemPort<'_> {
    fn entry_bytes(&self) -> usize {
        match self {
            MemPort::Indirect { mdata, .. } => mdata.words * 4,
            MemPort::Region(region) => region.entry_bytes,
        }
    }

    fn words(&self) -> usize {
        match self {
            MemPort::Indirect { mdata, .. } => mdata.words,
            MemPort::Region(region) => region.entry_bytes / 4,
        }
    }

    fn depth(&self) -> usize {
        match self {
            MemPort::Indirect { depth, .. } => *depth,
            MemPort::Region(region) => region.depth as usize,
        }
    }
}

/// Finds how a bundle's memory is reached. Regions first: a region bundle has
/// no `maddr`.
fn mem_port<'a>(map: &'a RegisterMap, bundle: &str) -> Result<MemPort<'a>, String> {
    if let Some(region) = map.region(bundle) {
        return Ok(MemPort::Region(region));
    }
    let maddr =
        role_of(map, bundle, "maddr").ok_or_else(|| missing_memory(map, bundle, "maddr"))?;
    let mdata =
        role_of(map, bundle, "mdata").ok_or_else(|| missing_memory(map, bundle, "mdata"))?;
    let depth = role_of(map, bundle, "depth")
        .and_then(|r| r.value)
        .ok_or_else(|| format!("`{bundle}` does not say how deep it is."))?
        as usize;
    Ok(MemPort::Indirect {
        maddr,
        mdata,
        depth,
    })
}

/// Where word `w` of entry `e` is in the window. For an indirect port it is
/// in `mdata` (`maddr` picks the entry); for a region it is the address.
fn word_at(port: &MemPort, e: usize, w: usize) -> u32 {
    match port {
        MemPort::Indirect { mdata, .. } => mdata.offset as u32 + 4 * w as u32,
        // A moving window shows only one page. `entry_page` names the page,
        // and the batch sets `base` first.
        MemPort::Region(region) => {
            (region.window_base + (e * region.entry_bytes) % region.size_bytes + 4 * w) as u32
        }
    }
}

/// The moving-window page that holds entry `e`. 0 for a fixed window.
fn entry_page(port: &MemPort, e: usize) -> u64 {
    match port {
        MemPort::Region(region) if region.is_aperture() => {
            (e * region.entry_bytes) as u64 / region.size_bytes as u64
        }
        _ => 0,
    }
}

/// Sets `base` for a moving window (the `MemPort` version of `set_page`).
fn set_mem_page(
    b: &mut Batch,
    map: &RegisterMap,
    port: &MemPort,
    e: usize,
    master: &str,
) -> Result<(), String> {
    if let MemPort::Region(region) = port {
        hns_host::region::set_page(b, map, region, entry_page(port, e), master)?;
    }
    Ok(())
}

/// Splits entries `from..to` at moving-window pages and at batch size.
fn entry_groups(port: &MemPort, from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = from;
    for e in from..to {
        // Split by length too. A large window makes a page millions of
        // entries, and one batch of that over JTAG needs gigabytes of frames.
        if entry_page(port, e) != entry_page(port, start) || e - start >= MAX_BATCH_ENTRIES {
            out.push((start, e));
            start = e;
        }
    }
    if start < to {
        out.push((start, to));
    }
    out
}

/// Splits one entry of the file into 32-bit window words, padding with 0.
fn entry_words(chunk: &[u8], words: usize) -> Vec<u32> {
    (0..words)
        .map(|w| {
            let mut v = 0u32;
            for byte in 0..4 {
                if let Some(&x) = chunk.get(w * 4 + byte) {
                    v |= (x as u32) << (8 * byte);
                }
            }
            v
        })
        .collect()
}

/// Writes one piece through the window, entry by entry.
fn write_entries(
    bus: &mut Bus,
    map: &RegisterMap,
    port: &MemPort,
    p: &Piece,
) -> Result<(), String> {
    let master = bus.master();
    let entry_bytes = port.entry_bytes();
    let words = port.words();
    let mut b = mem_batch(port);
    set_mem_page(&mut b, map, port, p.entry, master)?;
    match port {
        MemPort::Indirect { maddr, mdata, .. } => {
            b.write(maddr.offset as u32, p.entry as u32);
            for chunk in p.bytes.chunks(entry_bytes) {
                // Lowest word first. The highest word commits the entry.
                for (w, v) in entry_words(chunk, words).into_iter().enumerate() {
                    b.write(mdata.offset as u32 + 4 * w as u32, v);
                }
            }
        }
        MemPort::Region(_) => {
            // The address is in each access, so just stream the words. A
            // moving window cannot cross a page, so split there.
            let entries: Vec<&[u8]> = p.bytes.chunks(entry_bytes).collect();
            let mut page = entry_page(port, p.entry);
            let mut in_batch = 0usize;
            for (i, chunk) in entries.iter().enumerate() {
                let e = p.entry + i;
                // Split at pages and by length. A large window makes a page
                // millions of entries, too many for one round trip.
                if entry_page(port, e) != page || in_batch >= MAX_BATCH_ENTRIES {
                    bus.run(&b)?;
                    b = mem_batch(port);
                    set_mem_page(&mut b, map, port, e, master)?;
                    page = entry_page(port, e);
                    in_batch = 0;
                }
                in_batch += 1;
                for (w, v) in entry_words(chunk, words).into_iter().enumerate() {
                    b.write(word_at(port, e, w), v);
                }
            }
        }
    }
    bus.run(&b)?;
    Ok(())
}

/// Reads one piece back through the window and compares it.
fn check_entries(
    bus: &mut Bus,
    map: &RegisterMap,
    port: &MemPort,
    p: &Piece,
) -> Result<(), String> {
    let master = bus.master();
    let entry_bytes = port.entry_bytes();
    let words = port.words();
    for (i, chunk) in p.bytes.chunks(entry_bytes).enumerate() {
        let mut b = mem_batch(port);
        set_mem_page(&mut b, map, port, p.entry + i, master)?;
        let hs: Vec<_> = match port {
            MemPort::Indirect { maddr, mdata, .. } => {
                b.write(maddr.offset as u32, (p.entry + i) as u32);
                (0..words)
                    .map(|w| b.read(mdata.offset as u32 + 4 * w as u32))
                    .collect()
            }
            MemPort::Region(region) => {
                let at = (region.window_base + (p.entry + i) * entry_bytes) as u32;
                (0..words).map(|w| b.read(at + 4 * w as u32)).collect()
            }
        };
        let got = bus.run(&b)?;
        for (w, want) in entry_words(chunk, words).into_iter().enumerate() {
            let h = hs[w];
            if got[h] != want {
                return Err(format!(
                    "entry {} word {w} reads {:#010x}, but the file has {want:#010x}.\n\
                     The memory does not hold what was written. Check the depth and the \
                     entry width against Harness.toml.",
                    p.entry + i,
                    got[h]
                ));
            }
        }
    }
    Ok(())
}

/// A memory bundle at its place in the DUT's address space.
#[derive(Clone)]
struct Span {
    bundle: String,
    /// The DUT address of entry 0 (`dut_base`, else 0).
    base: u64,
    /// Bytes the host can reach.
    bytes: u64,
    /// The DUT writes it. Only such a memory shows what the program stored.
    dut_writes: bool,
}

impl Span {
    fn covers(&self, addr: u64, len: u64) -> bool {
        addr >= self.base && addr - self.base + len <= self.bytes
    }
}

/// Bytes of zeros to write after a segment's file bytes.
///
/// Past the file bytes the program expects zeros. A loader clears them, and
/// riscv-tests (`-v`) relies on it: what the last program left there makes it
/// fail. Only the tail of a segment with file bytes is cleared (`.bss` after
/// `.data`). A segment that is all zero-fill is often the stack, megabytes
/// that the startup code does not need cleared and that take long to clear
/// over JTAG. The tail stops where a memory it goes to ends.
fn zero_fill(segment: &hns_host::elf::Segment, into: &[&Span]) -> u64 {
    let filled = segment.paddr + segment.bytes.len() as u64;
    if segment.bytes.is_empty() {
        return 0;
    }
    into.iter()
        .map(|s| (s.base + s.bytes).min(segment.paddr + segment.memsz))
        .min()
        .unwrap_or(filled)
        .saturating_sub(filled)
}

/// Every memory bundle in the map, with its DUT address.
fn spans(map: &RegisterMap) -> Result<Vec<Span>, String> {
    let mut names: Vec<String> = map
        .regions
        .iter()
        .filter(|r| r.kind.as_deref() == Some("memory"))
        .map(|r| r.name.clone())
        .collect();
    for r in &map.registers {
        if r.role.as_deref() == Some("maddr")
            && let Some(bundle) = &r.bundle
            && !names.contains(bundle)
        {
            names.push(bundle.clone());
        }
    }
    names
        .into_iter()
        .map(|bundle| {
            let port = mem_port(map, &bundle)?;
            let bytes = match &port {
                MemPort::Region(region) => region.reach_bytes(),
                _ => (port.depth() * port.entry_bytes()) as u64,
            };
            Ok(Span {
                base: map.dut_base.get(&bundle).copied().unwrap_or(0),
                bytes,
                dut_writes: !map.dut_read_only.contains(&bundle),
                bundle,
            })
        })
        .collect()
}

/// Says where the memories are, for an address none of them covers.
fn span_list(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|s| {
            format!(
                "  {:<12} {:#x}..{:#x}{}",
                s.bundle,
                s.base,
                s.base + s.bytes,
                if s.dut_writes {
                    ""
                } else {
                    " (the DUT only reads it)"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// DUT memory through the window, by DUT byte address.
///
/// The window moves whole 32-bit words and whole entries, so a write of part
/// of an entry reads the entry first. That is safe for RTT: the DUT only
/// reads the bytes the host writes (the down buffer and the read offset of
/// an up channel), and the other half of the word is the host's too.
struct WindowMem<'a> {
    bus: &'a mut Bus,
    map: &'a RegisterMap,
    spans: Vec<Span>,
}

impl WindowMem<'_> {
    /// Entries `from..to` of a memory, as bytes.
    fn read_entries(&mut self, bundle: &str, from: usize, to: usize) -> Result<Vec<u8>, String> {
        let port = mem_port(self.map, bundle)?;
        let master = self.bus.master();
        let words = port.words();
        let mut out = Vec::with_capacity((to - from) * port.entry_bytes());
        for (start, end) in entry_groups(&port, from, to) {
            let mut b = mem_batch(&port);
            set_mem_page(&mut b, self.map, &port, start, master)?;
            let mut hs = Vec::new();
            for e in start..end {
                if let MemPort::Indirect { maddr, .. } = &port {
                    b.write(maddr.offset as u32, e as u32);
                }
                for w in 0..words {
                    hs.push(b.read(word_at(&port, e, w)));
                }
            }
            let got = self.bus.run(&b)?;
            for h in hs {
                out.extend_from_slice(&got[h].to_le_bytes());
            }
        }
        Ok(out)
    }

    /// The entries that hold `addr..addr + len` in `span`, and where the
    /// range starts inside the first.
    fn entries_of(
        &self,
        span: &Span,
        addr: u64,
        len: usize,
    ) -> Result<(usize, usize, usize), String> {
        let entry_bytes = mem_port(self.map, &span.bundle)?.entry_bytes();
        let off = (addr - span.base) as usize;
        Ok((
            off / entry_bytes,
            (off + len).div_ceil(entry_bytes),
            off % entry_bytes,
        ))
    }

    /// Up to `len` bytes from `addr`, from the memory the DUT fetches from:
    /// where two memories hold the address, the one the DUT does not write
    /// (a preloaded instruction memory). Fewer at the end of the memory.
    fn read_fetch(&mut self, addr: u64, len: usize) -> Result<Vec<u8>, String> {
        let (bundle, base, bytes) = self
            .spans
            .iter()
            .filter(|s| s.covers(addr, 1))
            .min_by_key(|s| s.dut_writes)
            .map(|s| (s.bundle.clone(), s.base, s.bytes))
            .ok_or_else(|| {
                format!(
                    "no memory holds {addr:#x}. The memories are at:\n{}",
                    span_list(&self.spans)
                )
            })?;
        let len = len.min((base + bytes - addr) as usize);
        let span = Span {
            bundle: bundle.clone(),
            base,
            bytes,
            dut_writes: false,
        };
        let (from, to, skip) = self.entries_of(&span, addr, len)?;
        let got = self.read_entries(&bundle, from, to)?;
        Ok(got[skip..skip + len].to_vec())
    }
}

impl hns_host::rtt::Memory for WindowMem<'_> {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let len = buf.len() as u64;
        // A memory the DUT writes first: a preloaded copy of the same address
        // does not see what the program stored.
        let span = self
            .spans
            .iter()
            .filter(|s| s.covers(addr, len))
            .max_by_key(|s| s.dut_writes)
            .ok_or_else(|| {
                format!(
                    "no memory holds {addr:#x}..{:#x}. The memories are at:\n{}",
                    addr + len,
                    span_list(&self.spans)
                )
            })?;
        let (bundle, (from, to, skip)) =
            (span.bundle.clone(), self.entries_of(span, addr, buf.len())?);
        let bytes = self.read_entries(&bundle, from, to)?;
        buf.copy_from_slice(&bytes[skip..skip + buf.len()]);
        Ok(())
    }

    fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        self.write_to(None, addr, data)
    }
}

impl WindowMem<'_> {
    /// Writes into every memory that holds `addr..`, or with `only`, into
    /// that one.
    fn write_to(&mut self, only: Option<&str>, addr: u64, data: &[u8]) -> Result<(), String> {
        let len = data.len() as u64;
        let targets: Vec<(String, (usize, usize, usize))> = self
            .spans
            .iter()
            .filter(|s| s.covers(addr, len))
            .filter(|s| only.is_none_or(|b| s.bundle == b))
            .map(|s| Ok((s.bundle.clone(), self.entries_of(s, addr, data.len())?)))
            .collect::<Result<_, String>>()?;
        if targets.is_empty() {
            return Err(format!(
                "no memory holds {addr:#x}..{:#x}. The memories are at:\n{}",
                addr + len,
                span_list(&self.spans)
            ));
        }
        // Every copy, as `cpu boot` loads every copy.
        for (bundle, (from, to, skip)) in targets {
            let port = mem_port(self.map, &bundle)?;
            let mut bytes = if skip == 0 && data.len().is_multiple_of(port.entry_bytes()) {
                vec![0; data.len()]
            } else {
                self.read_entries(&bundle, from, to)?
            };
            bytes[skip..skip + data.len()].copy_from_slice(data);
            let piece = Piece {
                entry: from,
                addr: None,
                bytes,
            };
            write_entries(self.bus, self.map, &port, &piece)?;
        }
        Ok(())
    }
}

/// What `cpu boot` writes at an address: bytes of the ELF, or the zeros
/// after them.
#[derive(Clone, Copy)]
enum Fill<'a> {
    Bytes(&'a [u8]),
    Zeros(usize),
}

impl Fill<'_> {
    fn len(&self) -> usize {
        match self {
            Fill::Bytes(b) => b.len(),
            Fill::Zeros(n) => *n,
        }
    }

    /// `len` bytes from `from`.
    fn part(&self, from: usize, len: usize) -> Fill<'_> {
        match self {
            Fill::Bytes(b) => Fill::Bytes(&b[from..from + len]),
            Fill::Zeros(_) => Fill::Zeros(len),
        }
    }

    fn copy_to(&self, out: &mut [u8]) {
        match self {
            Fill::Bytes(b) => out.copy_from_slice(b),
            Fill::Zeros(_) => out.fill(0),
        }
    }
}

/// Splits `len` bytes at offset `off` of a memory with `entry`-byte entries:
/// the part of an entry at the start, the whole entries, and the part of an
/// entry at the end. The three add up to `len`.
fn split_entries(off: u64, len: u64, entry: u64) -> (u64, u64, u64) {
    let head = ((entry - off % entry) % entry).min(len);
    let whole = (len - head) / entry * entry;
    (head, whole, len - head - whole)
}

/// The memory that `cpu boot` has the card write, with the card's mover. The
/// size decides, as for `load`. The card reaches one memory only.
fn boot_card(
    cli: &Cli,
    mem: &mut WindowMem,
    plan: &[(&hns_host::elf::Segment, Vec<String>, u64)],
    total: u64,
) -> Result<Option<(String, Mover)>, String> {
    let mut names: Vec<&String> = plan.iter().flat_map(|(_, names, _)| names).collect();
    names.sort();
    names.dedup();
    for bundle in names {
        let port = mem_port(mem.map, bundle)?;
        let master = mem.bus.master();
        let chosen = route(
            mem.map,
            master,
            "cpu boot",
            bundle,
            &port,
            total,
            DMA_WRITE_ABOVE,
            None,
        )?;
        if let Route::Card { .. } = chosen
            && let Some(mover) = open_route(mem.bus, mem.map, cli, chosen)?
        {
            return Ok(Some((bundle.clone(), mover)));
        }
    }
    Ok(None)
}

/// Writes at `addr` in every memory that holds it, as `WindowMem::write`
/// does. In the card's memory the card writes the whole entries; only a part
/// of an entry at either end goes through the window.
fn boot_write(
    mem: &mut WindowMem,
    card: &mut Option<(String, Mover)>,
    addr: u64,
    fill: Fill,
) -> Result<(), String> {
    fn window(mem: &mut WindowMem, only: Option<&str>, at: u64, part: Fill) -> Result<(), String> {
        match part {
            Fill::Bytes([]) | Fill::Zeros(0) => Ok(()),
            Fill::Bytes(b) => mem.write_to(only, at, b),
            Fill::Zeros(n) => mem.write_to(only, at, &vec![0; n]),
        }
    }
    let len = fill.len() as u64;
    let card_base = card.as_ref().and_then(|(name, _)| {
        mem.spans
            .iter()
            .find(|s| &s.bundle == name && s.covers(addr, len))
            .map(|s| s.base)
    });
    let (Some((name, mover)), Some(base)) = (card, card_base) else {
        return window(mem, None, addr, fill);
    };
    // Any other memory that holds it, through the window.
    let others: Vec<String> = mem
        .spans
        .iter()
        .filter(|s| &s.bundle != name && s.covers(addr, len))
        .map(|s| s.bundle.clone())
        .collect();
    for other in &others {
        window(mem, Some(other), addr, fill)?;
    }
    let off = addr - base;
    let entry = mem_port(mem.map, name)?.entry_bytes() as u64;
    let (head, whole, tail) = split_entries(off, len, entry);
    window(mem, Some(name), addr, fill.part(0, head as usize))?;
    let mut done = 0;
    while done < whole {
        let n = (whole - done).min(mover.chunk as u64);
        let part = fill.part((head + done) as usize, n as usize);
        mover.send(mem.bus, mem.map, off + head + done, n as usize, |page| {
            part.copy_to(page)
        })?;
        done += n;
    }
    let at = head + whole;
    window(
        mem,
        Some(name),
        addr + at,
        fill.part(at as usize, tail as usize),
    )
}

/// Fills `bytes` of zeros from `addr` into the memory `name`, by the card
/// when the card has that memory.
fn boot_write_one(
    mem: &mut WindowMem,
    card: &mut Option<(String, Mover)>,
    name: &str,
    addr: u64,
    bytes: u64,
) -> Result<(), String> {
    // A piece at a time, so the window path holds no buffer of the whole
    // memory.
    const PIECE: u64 = 64 << 20;
    let mut done = 0;
    while done < bytes {
        let n = (bytes - done).min(PIECE);
        let at = addr + done;
        match card.as_mut().filter(|(card_name, _)| card_name == name) {
            Some(_) => boot_write(mem, card, at, Fill::Zeros(n as usize))?,
            None => mem.write_to(Some(name), at, &vec![0; n as usize])?,
        }
        done += n;
    }
    Ok(())
}

/// The time taken and the rate, such as `0.21 s, 320.5 MB/s`.
fn took_and_rate(bytes: u64, took: std::time::Duration) -> String {
    let secs = took.as_secs_f64();
    let kbps = bytes as f64 / secs / 1e3;
    if kbps < 1e3 {
        format!("{secs:.2} s, {kbps:.1} KB/s")
    } else {
        format!("{secs:.2} s, {:.1} MB/s", kbps / 1e3)
    }
}

/// Reads back what `boot_write` wrote and compares it, by the same routes.
fn boot_check(
    mem: &mut WindowMem,
    card: &mut Option<(String, Mover)>,
    addr: u64,
    fill: Fill,
) -> Result<(), String> {
    fn window(mem: &mut WindowMem, bundle: &str, at: u64, part: Fill) -> Result<(), String> {
        if part.len() == 0 {
            return Ok(());
        }
        let span = mem
            .spans
            .iter()
            .find(|s| s.bundle == bundle)
            .ok_or_else(|| format!("no memory named `{bundle}`"))?;
        let (from, to, skip) = mem.entries_of(span, at, part.len())?;
        let got = mem.read_entries(bundle, from, to)?;
        compare(bundle, at, &got[skip..skip + part.len()], part)
    }
    let len = fill.len() as u64;
    let holders: Vec<(String, u64)> = mem
        .spans
        .iter()
        .filter(|s| s.covers(addr, len))
        .map(|s| (s.bundle.clone(), s.base))
        .collect();
    for (bundle, base) in holders {
        let Some((_, mover)) = card.as_mut().filter(|(name, _)| *name == bundle) else {
            window(mem, &bundle, addr, fill)?;
            continue;
        };
        let off = addr - base;
        let entry = mem_port(mem.map, &bundle)?.entry_bytes() as u64;
        let (head, whole, tail) = split_entries(off, len, entry);
        window(mem, &bundle, addr, fill.part(0, head as usize))?;
        let chunk = mover.chunk as u64;
        let mut done = 0;
        while done < whole {
            let n = (whole - done).min(chunk);
            // Only a part of the same size can follow on the other half.
            let next = Some(done + n)
                .filter(|&d| d < whole && whole - d >= n)
                .map(|d| off + head + d);
            let got = mover.fetch(mem.bus, mem.map, off + head + done, n as usize, next)?;
            let at = addr + head + done;
            compare(
                &bundle,
                at,
                got,
                fill.part((head + done) as usize, n as usize),
            )?;
            done += n;
        }
        let at = head + whole;
        window(
            mem,
            &bundle,
            addr + at,
            fill.part(at as usize, tail as usize),
        )?;
    }
    Ok(())
}

/// Compares bytes read from `bundle` at DUT address `at` with what was
/// written there.
fn compare(bundle: &str, at: u64, got: &[u8], want: Fill) -> Result<(), String> {
    let wanted = |i: usize| match want {
        Fill::Bytes(b) => b[i],
        Fill::Zeros(_) => 0,
    };
    let Some(i) = (0..got.len()).find(|&i| got[i] != wanted(i)) else {
        return Ok(());
    };
    Err(format!(
        "{:#x} in `{bundle}` reads {:#04x}, but the ELF puts {:#04x} there.\n\
         The memory does not hold what was loaded. Check `dut_base` and the depth \
         against Harness.toml.",
        at + i as u64,
        got[i],
        wanted(i)
    ))
}

/// Exits with the program's status. 0 returns, so the caller ends normally.
fn exit_with(code: i32) -> Result<(), String> {
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// What `tohost` says, riscv-tests style: 1 is a pass, `(code << 1) | 1` a
/// failure with `code`. An even value is an HTIF system call, which only
/// `wait_tohost` answers (and only when the ELF has `fromhost`).
fn tohost_status(value: u64) -> Result<Option<i32>, String> {
    match value {
        0 => Ok(None),
        v if v & 1 == 1 => Ok(Some(((v >> 1) as i32).min(255))),
        v => Err(format!(
            "the program wrote {v:#x} to `tohost`, an HTIF system call.\n\
             Only the exit values are handled: 1 for a pass, (code << 1) | 1 for a failure."
        )),
    }
}

/// The RTT block of an ELF: its address and, from the symbol, its size.
fn rtt_place(elf: &hns_host::elf::Elf, attach: &AttachArgs) -> Option<(u64, Option<u64>)> {
    match attach.rtt {
        Some(addr) => Some((addr, None)),
        None => elf.symbol("_SEGGER_RTT").map(|s| (s.value, Some(s.size))),
    }
}

/// How `boot` starts the console.
#[derive(Clone, Copy)]
enum Start {
    /// Load the ELF and run it; with `halt`, stop at the first instruction,
    /// and with `catch`, stop on a fault. With `verify`, read it back first;
    /// with `zero`, fill the memories it goes to with zeros before.
    Load {
        halt: bool,
        catch: bool,
        verify: bool,
        zero: bool,
    },
    /// Connect to a program that is already running.
    Attach,
}

/// Loads (with `Start::Load`) and runs an ELF, then stays on its console.
/// Returns the program's exit status.
fn boot(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    path: &PathBuf,
    attach: &AttachArgs,
    start: Start,
) -> Result<i32, String> {
    let verify = matches!(start, Start::Load { verify: true, .. });
    let zero = matches!(start, Start::Load { zero: true, .. });
    let (load, halt, catch) = match start {
        Start::Load { halt, catch, .. } => (true, halt, catch),
        Start::Attach => (false, false, false),
    };
    // Everything that can be wrong with the file is found before the board
    // is touched.
    let raw = std::fs::read(path).map_err(|e| read_error(path, e))?;
    let elf = hns_host::elf::Elf::parse(&raw)?;
    let ptr = if elf.wide { 8 } else { 4 };
    let rtt_at = rtt_place(&elf, attach);
    let tohost = elf.symbol("tohost").map(|s| s.value);
    let spans = spans(map)?;
    // The `ebreak` of a semihosting call must halt into the debugger, which
    // takes `dcsr.ebreakm` set before the program runs.
    let semihosting = elf
        .segments
        .iter()
        .any(|s| hns_host::semihosting::appears_in(&s.bytes));
    if semihosting && dmi_base(map, None).is_err() {
        return Err(
            "the program calls the host (semihosting), and answering takes a Debug Module. \
             Give the core's DMI a bundle with `backing = \"dmi\"`."
                .to_string(),
        );
    }

    // (segment, memories it goes to)
    let mut plan = Vec::new();
    if load {
        for segment in elf.segments.iter().filter(|s| !s.bytes.is_empty()) {
            let len = segment.bytes.len() as u64;
            let into: Vec<&Span> = spans
                .iter()
                .filter(|s| s.covers(segment.paddr, len))
                .collect();
            if into.is_empty() {
                return Err(format!(
                    "a segment goes to {:#x}..{:#x}, and no memory holds all of it. \
                     The memories are at:\n{}\n\
                     Set `dut_base` on the memory in Harness.toml, or link the program \
                     for these addresses.",
                    segment.paddr,
                    segment.paddr + len,
                    span_list(&spans)
                ));
            }
            // `.bss` and the stack need room too, but a generous stack in the
            // linker script is common, so this only warns.
            for s in &into {
                if !s.covers(segment.paddr, segment.memsz) {
                    eprintln!(
                        "warning: the segment at {:#x} needs {:#x} bytes in memory, past the end \
                         of `{}`. Its zero-filled part (.bss, the stack) has no memory there.",
                        segment.paddr, segment.memsz, s.bundle
                    );
                }
            }
            let zeros = zero_fill(segment, &into);
            plan.push((
                segment,
                into.iter().map(|s| s.bundle.clone()).collect::<Vec<_>>(),
                zeros,
            ));
        }
        if plan.is_empty() {
            return Err("this ELF has nothing to load".to_string());
        }
    }

    // The program goes into memories that may still be calibrating.
    for span in &spans {
        calibrated(bus, map, &span.bundle)?;
    }
    let mut mem = WindowMem { bus, map, spans };
    if load {
        reset(mem.bus, map, true, false)?;
        // The memories to fill with zeros first, whole.
        let mut cleared: Vec<(String, u64, u64)> = Vec::new();
        if zero {
            for (_, names, _) in &plan {
                for name in names {
                    if let Some(span) = mem.spans.iter().find(|s| &s.bundle == name)
                        && !cleared.iter().any(|(n, ..)| n == name)
                    {
                        cleared.push((name.clone(), span.base, span.bytes));
                    }
                }
            }
        }
        let total: u64 = plan
            .iter()
            .map(|(segment, _, zeros)| segment.bytes.len() as u64 + zeros)
            .sum::<u64>()
            + cleared.iter().map(|(_, _, bytes)| bytes).sum::<u64>();
        let started = std::time::Instant::now();
        let mut card = boot_card(cli, &mut mem, &plan, total)?;
        let result = (|| -> Result<(), String> {
            for (name, base, bytes) in &cleared {
                let at = std::time::Instant::now();
                boot_write_one(&mut mem, &mut card, name, *base, *bytes)?;
                println!(
                    "  {base:#012x} -> {name}  {bytes} bytes of zeros ({})",
                    took_and_rate(*bytes, at.elapsed())
                );
            }
            for (segment, names, zeros) in &plan {
                let bytes = Fill::Bytes(&segment.bytes);
                boot_write(&mut mem, &mut card, segment.paddr, bytes)?;
                println!(
                    "  {:#012x} -> {}  {} bytes",
                    segment.paddr,
                    names.join(", "),
                    segment.bytes.len()
                );
                if *zeros > 0 {
                    let at = segment.paddr + segment.bytes.len() as u64;
                    boot_write(&mut mem, &mut card, at, Fill::Zeros(*zeros as usize))?;
                    println!(
                        "  {at:#012x} -> {}  {zeros} bytes of zeros",
                        names.join(", ")
                    );
                }
            }
            if let Some((_, mover)) = &mut card {
                mover.report_losses(mem.bus, map)?;
            }
            let how = if card.is_some() {
                "by the card, the ends of entries through the window"
            } else {
                "through the window"
            };
            println!(
                "loaded {total} bytes in {} ({how})",
                took_and_rate(total, started.elapsed())
            );
            if verify {
                let started = std::time::Instant::now();
                for (segment, _, zeros) in &plan {
                    let bytes = Fill::Bytes(&segment.bytes);
                    boot_check(&mut mem, &mut card, segment.paddr, bytes)?;
                    let at = segment.paddr + segment.bytes.len() as u64;
                    boot_check(&mut mem, &mut card, at, Fill::Zeros(*zeros as usize))?;
                }
                println!(
                    "verified in {}: what is in the memory is what is in the ELF",
                    took_and_rate(total, started.elapsed())
                );
            }
            Ok(())
        })();
        close_mover(card.map(|(_, mover)| mover), mem.bus, map, result)?;
        // A control block left by the last program would be taken for a live
        // one before the new program sets up its own. Clearing just the block
        // is enough; zeroing all of .bss and the stack takes long over JTAG.
        if let Some((addr, size)) = rtt_at {
            let size = size.unwrap_or(hns_host::rtt::MAGIC.len() as u64);
            hns_host::rtt::Memory::write(&mut mem, addr, &vec![0; size as usize])?;
        }
        if let Some(addr) = tohost {
            hns_host::rtt::Memory::write(&mut mem, addr, &[0; 8][..ptr as usize])?;
        }
        if halt || catch || semihosting {
            debug_module(mem.bus, map)?.halt_on_reset(true)?;
        } else if dmi_base(map, None).is_ok() {
            // A halt request that `hio count` left would halt the new program
            // at its first instruction; attaching clears it. A Debug Module
            // on the DUT reset cannot be reached now, and its reset clears it.
            let _ = debug_module(mem.bus, map);
        }
        reset(mem.bus, map, false, true)?;
    }

    let program = Program {
        elf: &elf,
        rtt_at,
        tohost,
        ptr,
        attach,
        semihosting,
        wait: false,
    };
    if halt || catch || (semihosting && load) {
        let mut dm = debug_module(mem.bus, map)?;
        let waited = dm.wait_halted();
        dm.halt_on_reset(false)?;
        waited?;
        if catch {
            let taken = dm.catch_exceptions(hns_host::dm::FAULTS)?;
            println!("{}", catching(taken));
        }
        if semihosting {
            println!("semihosting: answering the terminal, the exit and the time");
        }
        if !halt {
            dm.resume()?;
        }
    }
    if halt {
        let stop = stop_line(mem.bus, map, Some(&elf))?;
        return console(cli, &mut mem, &program, None, Some(stop));
    }

    let Some((rtt_addr, rtt_size)) = rtt_at else {
        return match tohost {
            Some(addr) => {
                let fromhost = elf.symbol("fromhost").map(|s| s.value);
                wait_tohost(&mut mem, addr, fromhost, ptr, attach.timeout)
            }
            None => {
                println!("no `_SEGGER_RTT` and no `tohost` in the ELF: nothing to wait for");
                Ok(0)
            }
        };
    };
    let rtt = wait_rtt(&mut mem, rtt_addr, ptr, rtt_size, attach)?;
    let link = Link::open(&mut mem, rtt)?;
    console(cli, &mut mem, &program, Some(link), None)
}

/// `cpu wait`: watches a running program as the console does, without the
/// keyboard, until it halts, exits or runs out of time.
fn cpu_wait(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    path: Option<&PathBuf>,
    attach: &AttachArgs,
) -> Result<i32, String> {
    let elf = match path {
        Some(path) => {
            let raw = std::fs::read(path).map_err(|e| read_error(path, e))?;
            hns_host::elf::Elf::parse(&raw)?
        }
        None if attach.rtt.is_some() => {
            return Err("`--rtt` needs the ELF, which says how wide its pointers are.".to_string());
        }
        None => hns_host::elf::Elf::default(),
    };
    let rtt_at = rtt_place(&elf, attach);
    let tohost = elf.symbol("tohost").map(|s| s.value);
    if dmi_base(map, None).is_err() && rtt_at.is_none() && tohost.is_none() {
        return Err(match path {
            None => "nothing to wait for: this design has no Debug Module to see a halt. \
                     Give the program's ELF, so its exit can be seen."
                .to_string(),
            Some(_) => "nothing to wait for: the design has no Debug Module, and the ELF has \
                        no `_SEGGER_RTT` and no `tohost`."
                .to_string(),
        });
    }
    let program = Program {
        elf: &elf,
        rtt_at,
        tohost,
        ptr: if elf.wide { 8 } else { 4 },
        attach,
        semihosting: false,
        wait: true,
    };
    let spans = spans(map)?;
    let mut mem = WindowMem { bus, map, spans };
    console(cli, &mut mem, &program, None, None)
}

/// The Debug Module for `boot --halt`, which must be up while the DUT is
/// held in reset.
fn debug_module<'a>(
    bus: &'a mut Bus,
    map: &RegisterMap,
) -> Result<hns_host::dm::Debug<WindowDmi<'a>>, String> {
    let base = dmi_base(map, None)?;
    hns_host::dm::Debug::attach(WindowDmi::new(bus, map, base), 0).map_err(|e| {
        format!(
            "{e}\n`--halt` needs the Debug Module up while the DUT is held in reset. \
             Give its reset port in the `dmi` bundle (`reset = \"<port>\"`), so it \
             takes the harness reset instead."
        )
    })
}

/// What the console needs to know about the program.
struct Program<'a> {
    elf: &'a hns_host::elf::Elf,
    /// Where the RTT control block is, and how large.
    rtt_at: Option<(u64, Option<u64>)>,
    tohost: Option<u64>,
    /// Bytes in a pointer.
    ptr: u64,
    attach: &'a AttachArgs,
    /// The program may call the host (semihosting).
    semihosting: bool,
    /// `cpu wait`: no keys, no prompt, and a halt ends it.
    wait: bool,
}

/// The RTT control block the console reads and types into.
struct Link {
    rtt: hns_host::rtt::Rtt,
    /// The up channel named `hio-exit`.
    exit: Option<u64>,
    can_type: bool,
}

impl Link {
    fn open(mem: &mut WindowMem, rtt: hns_host::rtt::Rtt) -> Result<Self, String> {
        let exit = rtt.find(mem, hns_host::rtt::Dir::Up, "hio-exit")?;
        Ok(Link {
            can_type: rtt.down > 0,
            exit,
            rtt,
        })
    }

    fn hello(&self) -> String {
        format!(
            "hio: connected to RTT at {:#x}; Ctrl-A c debug prompt, Ctrl-A x leaves\n",
            self.rtt.addr
        )
    }
}

/// Polls `tohost` until the program reports. An HTIF `write` on the way
/// (riscv-tests' benchmarks print with it) is answered through `fromhost`.
fn wait_tohost(
    mem: &mut WindowMem,
    addr: u64,
    fromhost: Option<u64>,
    ptr: u64,
    timeout: Option<std::time::Duration>,
) -> Result<i32, String> {
    let started = std::time::Instant::now();
    loop {
        let mut raw = [0u8; 8];
        hns_host::rtt::Memory::read(mem, addr, &mut raw[..ptr as usize])?;
        let value = u64::from_le_bytes(raw);
        if value != 0
            && value & 1 == 0
            && let Some(fromhost) = fromhost
        {
            htif_call(mem, value, addr, fromhost)?;
            continue;
        }
        if let Some(code) = tohost_status(value)? {
            return Ok(code);
        }
        if let Some(limit) = timeout
            && started.elapsed() >= limit
        {
            eprintln!("{}", timed_out(limit));
            return Ok(TIMED_OUT);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Answers one HTIF system call, the way riscv-tests' `syscall()` makes it:
/// `tohost` holds the address of `magic_mem`, whose 64-bit words are the
/// call number and its arguments. Only `write` (64) to stdout or stderr is
/// answered. Its result goes to `magic_mem[0]`; then `tohost` is cleared and
/// `fromhost` set, which lets the program go on.
fn htif_call(mem: &mut WindowMem, magic: u64, tohost: u64, fromhost: u64) -> Result<(), String> {
    use hns_host::rtt::Memory;
    use std::io::Write;
    /// The HTIF system call number of `write`.
    const SYS_WRITE: u64 = 64;
    let mut raw = [0u8; 32];
    mem.read(magic, &mut raw)?;
    let word = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    let (which, fd, buf, len) = (word(0), word(1), word(2), word(3));
    if which != SYS_WRITE || !(1..=2).contains(&fd) {
        return Err(format!(
            "the program made HTIF system call {which} (arguments {fd:#x}, {buf:#x}, {len:#x}). \
             hio answers only `write` (64) to stdout or stderr."
        ));
    }
    let mut text = vec![0; len as usize];
    mem.read(buf, &mut text)?;
    if fd == 1 {
        std::io::stdout()
            .write_all(&text)
            .and_then(|()| std::io::stdout().flush())
    } else {
        std::io::stderr().write_all(&text)
    }
    .map_err(|e| format!("cannot print the program's output: {e}"))?;
    mem.write(magic, &len.to_le_bytes())?;
    mem.write(tohost, &[0; 8])?;
    mem.write(fromhost, &1u64.to_le_bytes())?;
    Ok(())
}

fn timed_out(limit: std::time::Duration) -> String {
    format!(
        "hio: the program did not exit within {} s (--timeout); exit status {TIMED_OUT}",
        limit.as_secs_f64()
    )
}

fn read_tohost(mem: &mut WindowMem, addr: u64, ptr: u64) -> Result<Option<i32>, String> {
    let mut raw = [0u8; 8];
    hns_host::rtt::Memory::read(mem, addr, &mut raw[..ptr as usize])?;
    tohost_status(u64::from_le_bytes(raw))
}

/// Looks once for the control block. `None` while the program has not set it
/// up yet.
fn try_rtt(
    mem: &mut WindowMem,
    addr: u64,
    ptr: u64,
    size: Option<u64>,
    attach: &AttachArgs,
) -> Result<Option<hns_host::rtt::Rtt>, String> {
    use hns_host::rtt::{AttachError, Layout, Rtt};
    let found = match attach.rtt_layout {
        Some(RttLayout::RttTarget) => Rtt::attach_as(mem, addr, Layout { ptr, field: ptr }),
        Some(RttLayout::Segger) => Rtt::attach_as(mem, addr, Layout { ptr, field: 4 }),
        None => Rtt::attach(mem, addr, ptr, size),
    };
    match found {
        Ok(rtt) => Ok(Some(rtt)),
        Err(AttachError::NotReady) => Ok(None),
        Err(AttachError::Broken(e)) => Err(e),
    }
}

/// Waits for the program to set up its control block.
fn wait_rtt(
    mem: &mut WindowMem,
    addr: u64,
    ptr: u64,
    size: Option<u64>,
    attach: &AttachArgs,
) -> Result<hns_host::rtt::Rtt, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(attach.wait_ms);
    loop {
        if let Some(rtt) = try_rtt(mem, addr, ptr, size, attach)? {
            return Ok(rtt);
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "the RTT control block at {addr:#x} did not appear within {} ms.\n\
                 Either the program has not reached its RTT setup, or the host cannot \
                 see it: a write-back data cache holds the block where the window does \
                 not look. Put RTT in memory the CPU does not cache, or wait longer \
                 with --wait-ms.",
                attach.wait_ms
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The console: up channel 0 to the terminal, keys to down channel 0, until
/// Ctrl-A x or until the program reports an exit status. Ctrl-A c switches to
/// the prompt and back.
///
/// Without a `link` (the program has not set up RTT yet, after `boot
/// --halt`) it starts at the prompt, and looks for the control block while
/// it waits.
fn console(
    cli: &Cli,
    mem: &mut WindowMem,
    program: &Program,
    mut link: Option<Link>,
    halted: Option<String>,
) -> Result<i32, String> {
    use std::io::Write;

    let elf = program.elf;
    let raw = if program.wait {
        RawTerminal::detached()
    } else {
        RawTerminal::enter()
    };
    let mut out = std::io::stdout();
    let mut ctrl_a = false;
    let mut idle = 0u32;
    // The debug prompt. While it is up, keys go to it and the target's
    // output waits in `held`.
    let mut prompt = Prompt::new(Level::Cpu, true);
    let mut at_prompt = halted.is_some();
    let mut held = Vec::new();
    let mut watch = HaltWatch::new(mem.bus, mem.map, program.semihosting);
    let started = std::time::Instant::now();
    match (&link, &halted) {
        (Some(_), _) if program.wait => {}
        (Some(link), _) => to_terminal(&raw, &mut out, link.hello().as_bytes())?,
        (None, Some(stop)) => {
            let text = format!("{stop}\n{}", prompt.text());
            to_terminal(&raw, &mut out, text.as_bytes())?;
        }
        (None, None) => {}
    }
    loop {
        let mut worked = false;

        if let Some(limit) = program.attach.timeout
            && started.elapsed() >= limit
        {
            // A raw terminal may have the cursor mid-line.
            let gap = if raw.active() { "\n" } else { "" };
            drop(raw);
            eprintln!("{gap}{}", timed_out(limit));
            return Ok(TIMED_OUT);
        }

        // Keys first, so typing is not held up behind a busy output.
        for key in raw.keys() {
            worked = true;
            if ctrl_a {
                ctrl_a = false;
                match key {
                    b'x' => {
                        drop(raw);
                        eprintln!();
                        return Ok(0);
                    }
                    b'c' if at_prompt && link.is_none() => {
                        let why = if program.rtt_at.is_some() {
                            "the program has not set up RTT yet: `resume` lets it run."
                        } else {
                            "the ELF has no `_SEGGER_RTT`, so there is no console."
                        };
                        let text = format!(
                            "\n({why} Ctrl-A x leaves.)\n{}{}",
                            prompt.text(),
                            prompt.edit.line
                        );
                        to_terminal(&raw, &mut out, text.as_bytes())?;
                        continue;
                    }
                    b'c' => {
                        at_prompt = !at_prompt;
                        if at_prompt {
                            let line = format!("\n{}{}", prompt.text(), prompt.edit.line);
                            to_terminal(&raw, &mut out, line.as_bytes())?;
                        } else {
                            to_terminal(&raw, &mut out, b"\n")?;
                            to_terminal(&raw, &mut out, &std::mem::take(&mut held))?;
                        }
                        continue;
                    }
                    _ => {}
                }
            } else if key == 0x01 {
                ctrl_a = true;
                continue;
            }
            if at_prompt {
                let mut echo = Vec::new();
                let line = prompt.edit.key(key, &mut echo);
                if raw.active() {
                    to_terminal(&raw, &mut out, &echo)?;
                }
                if let Some(line) = line {
                    // Commands print plain lines, so the terminal leaves raw
                    // mode while one runs.
                    raw.pause();
                    match prompt.run(&line, cli, mem.bus, mem.map, Some(elf)) {
                        Ok(Ran::Halted) => watch.sync(mem.bus),
                        Ok(Ran::Resumed) => watch.running(),
                        Ok(_) => {}
                        Err(e) => eprintln!("{e}"),
                    }
                    let _ = out.flush();
                    raw.resume();
                    to_terminal(&raw, &mut out, prompt.text().as_bytes())?;
                }
                continue;
            }
            if let Some(link) = &link
                && link.can_type
            {
                // A key that does not fit is dropped; the target is not reading.
                link.rtt.write_down(mem, 0, &[key])?;
            }
        }

        // At the prompt the output is kept for later, up to a limit; past it,
        // the target's own buffer holds the rest.
        if let Some(link) = &link
            && (!at_prompt || held.len() < HELD_MAX)
        {
            let text = link.rtt.read_up(mem, 0, 4096)?;
            if !text.is_empty() {
                worked = true;
                if at_prompt {
                    held.extend_from_slice(&text);
                } else {
                    to_terminal(&raw, &mut out, &text)?;
                }
            }
        }

        // A hart that halts by itself, at a breakpoint: say where, and go to
        // the prompt.
        let look = if worked { None } else { watch.look(mem.bus) };
        // A semihosting call may be waiting from before the console started,
        // so any halt is looked at once, not only a new one.
        if look.is_some() && program.semihosting && !watch.examined {
            match semihosting_call(mem, started)? {
                None => watch.examined = true,
                Some((outcome, said)) => {
                    // RTT output from before the call comes first.
                    if let hns_host::semihosting::Outcome::Exit(_) = outcome
                        && let Some(link) = &link
                        && !at_prompt
                    {
                        show_rest(mem, link, &raw, &mut out)?;
                    }
                    let mut text = said.stdout;
                    text.extend(said.stderr);
                    if at_prompt {
                        held.extend(text);
                    } else {
                        to_terminal(&raw, &mut out, &text)?;
                    }
                    match outcome {
                        hns_host::semihosting::Outcome::Exit(code) => {
                            drop(raw);
                            return Ok(code);
                        }
                        hns_host::semihosting::Outcome::Return(_) => {
                            watch.running();
                            continue;
                        }
                    }
                }
            }
        }
        // `cpu wait`: any halt is the end, also one from before it started.
        if program.wait && look.is_some() {
            if let Some(link) = &link {
                show_rest(mem, link, &raw, &mut out)?;
            }
            let stop = stop_line(mem.bus, mem.map, Some(elf)).unwrap_or_else(|e| e);
            println!("{stop}");
            return Ok(0);
        }
        if look == Some(true) {
            raw.pause();
            let stop = stop_line(mem.bus, mem.map, Some(elf)).unwrap_or_else(|e| e);
            raw.resume();
            // Without a terminal nobody can debug it, and waiting would hang
            // a test run.
            if !raw.active() {
                return Err(format!(
                    "{stop}\nThere is no terminal to debug it from, so hio stops here."
                ));
            }
            at_prompt = true;
            prompt.level = Level::Cpu;
            let text = format!("\n{stop}\n{}{}", prompt.text(), prompt.edit.line);
            to_terminal(&raw, &mut out, text.as_bytes())?;
            continue;
        }

        if !worked {
            idle += 1;
        } else {
            idle = 0;
        }

        // Not connected yet: look for the control block now and then. Its
        // output waits in `held` until Ctrl-A c.
        if link.is_none()
            && idle.is_multiple_of(16)
            && let Some((addr, size)) = program.rtt_at
            && let Some(rtt) = try_rtt(mem, addr, program.ptr, size, program.attach)?
        {
            let opened = Link::open(mem, rtt)?;
            if !program.wait {
                held.extend_from_slice(opened.hello().as_bytes());
            }
            link = Some(opened);
        }

        // The end of the program, after its last output is shown. Not while
        // at the prompt: a reset from there rebuilds the control block, and
        // the output is not shown yet.
        if !worked && !at_prompt {
            if let Some(link) = &link
                && let Some(n) = link.exit
            {
                let code = link.rtt.read_up(mem, n, 1)?;
                if let Some(&code) = code.first() {
                    show_rest(mem, link, &raw, &mut out)?;
                    drop(raw);
                    return Ok(code as i32);
                }
            }
            if let Some(addr) = program.tohost
                && let Some(code) = read_tohost(mem, addr, program.ptr)?
            {
                if let Some(link) = &link {
                    show_rest(mem, link, &raw, &mut out)?;
                }
                drop(raw);
                return Ok(code);
            }
            // The magic costs a round trip, so it is looked at only when idle.
            if let Some(link) = &link
                && idle.is_multiple_of(16)
                && !link.rtt.alive(mem)?
            {
                drop(raw);
                return Err(format!(
                    "the RTT control block at {:#x} is gone: the target was reset or \
                     reloaded under the console.",
                    link.rtt.addr
                ));
            }
        }
        if !worked {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// Target output kept while at the prompt.
const HELD_MAX: usize = 1 << 20;

/// Shows what the program wrote after the console last read, once it has
/// exited: it may write its last lines and exit between that read and the
/// look at its exit status.
fn show_rest(
    mem: &mut WindowMem,
    link: &Link,
    raw: &RawTerminal,
    out: &mut std::io::Stdout,
) -> Result<(), String> {
    loop {
        let text = link.rtt.read_up(mem, 0, 4096)?;
        if text.is_empty() {
            return Ok(());
        }
        to_terminal(raw, out, &text)?;
    }
}

/// Writes to the terminal. In raw mode a bare LF does not return the
/// carriage, so it gets a CR.
fn to_terminal(raw: &RawTerminal, out: &mut std::io::Stdout, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if bytes.is_empty() {
        return Ok(());
    }
    let text: Vec<u8> = if raw.active() {
        bytes
            .iter()
            .flat_map(|&b| {
                if b == b'\n' {
                    vec![b'\r', b'\n']
                } else {
                    vec![b]
                }
            })
            .collect()
    } else {
        bytes.to_vec()
    };
    out.write_all(&text)
        .and_then(|_| out.flush())
        .map_err(|e| e.to_string())
}

/// The line typed at the prompt. The terminal is raw, so this does its own
/// echo: printable keys, Backspace, Ctrl-C / Ctrl-U to drop the line, and the
/// up and down arrows for earlier lines.
#[derive(Default)]
struct LineEdit {
    line: String,
    history: Vec<String>,
    /// How far back in `history` the line came from; 0 is a new line.
    back: usize,
    /// An escape sequence being read.
    esc: Vec<u8>,
}

impl LineEdit {
    /// Takes one key. Returns the line when Enter ends it; `echo` gets what
    /// to show.
    fn key(&mut self, key: u8, echo: &mut Vec<u8>) -> Option<String> {
        if !self.esc.is_empty() || key == 0x1b {
            self.esc.push(key);
            match self.esc.as_slice() {
                [0x1b] | [0x1b, b'['] => return None,
                [0x1b, b'[', b'A'] => self.recall(true, echo),
                [0x1b, b'[', b'B'] => self.recall(false, echo),
                _ => {}
            }
            self.esc.clear();
            return None;
        }
        match key {
            b'\r' | b'\n' => {
                echo.push(b'\n');
                let line = std::mem::take(&mut self.line);
                self.back = 0;
                if !line.trim().is_empty() && self.history.last() != Some(&line) {
                    self.history.push(line.clone());
                }
                Some(line)
            }
            0x7f | 0x08 => {
                if self.line.pop().is_some() {
                    echo.extend_from_slice(b"\x08 \x08");
                }
                None
            }
            0x03 | 0x15 => {
                self.erase(echo);
                self.back = 0;
                None
            }
            0x20..=0x7e => {
                self.line.push(key as char);
                echo.push(key);
                None
            }
            _ => None,
        }
    }

    fn erase(&mut self, echo: &mut Vec<u8>) {
        for _ in 0..self.line.len() {
            echo.extend_from_slice(b"\x08 \x08");
        }
        self.line.clear();
    }

    /// Up (`older`) or down through the lines typed before.
    fn recall(&mut self, older: bool, echo: &mut Vec<u8>) {
        let back = if older {
            (self.back + 1).min(self.history.len())
        } else {
            self.back.saturating_sub(1)
        };
        if back == self.back {
            return;
        }
        self.back = back;
        self.erase(echo);
        if back > 0 {
            self.line = self.history[self.history.len() - back].clone();
            echo.extend_from_slice(self.line.as_bytes());
        }
    }
}

/// Which commands a bare word names at the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// The lines of a procedure file: `read dmem 0x100`, `cpu halt`.
    Top,
    /// `hio cpu` commands without `cpu`: `halt`, `step 3`.
    Cpu,
}

/// What a line at the prompt did to the hart, so that a halt someone typed
/// is not announced and one that follows a resume is.
#[derive(Debug, PartialEq, Eq)]
enum Ran {
    /// Nothing that moves the hart on purpose. A halt seen later is news:
    /// `break` on a running hart may hit at once.
    Done,
    /// Halted on purpose (`halt`, `step`, `reset --halt`).
    Halted,
    /// Let run (`resume`, a reset).
    Resumed,
    Quit,
}

/// The prompt: the line being typed and the level it is at.
struct Prompt {
    level: Level,
    edit: LineEdit,
    /// Inside `cpu boot` / `cpu console`, where Ctrl-A c is the way out.
    in_console: bool,
    /// Host memory handed to `host_mem` bundles. The top prompt only: the
    /// console has no single place to give it back.
    pages: Option<HostPages>,
}

/// What a line at the prompt asks for.
enum PromptAction {
    Nothing,
    /// Text to print, such as `help`.
    Say(String),
    Enter(Level),
    Quit,
    /// A `hio cpu` command.
    Cpu(CpuCmd),
    /// A line of a procedure file.
    Hio(Step),
}

impl Prompt {
    fn new(level: Level, in_console: bool) -> Self {
        Prompt {
            level,
            edit: LineEdit::default(),
            in_console,
            pages: (!in_console).then(HostPages::default),
        }
    }

    fn text(&self) -> &'static str {
        match self.level {
            Level::Top => "(hio) ",
            Level::Cpu => "(hio cpu) ",
        }
    }

    /// Runs one line.
    fn run(
        &mut self,
        line: &str,
        cli: &Cli,
        bus: &mut Bus,
        map: &RegisterMap,
        elf: Option<&hns_host::elf::Elf>,
    ) -> Result<Ran, String> {
        match prompt_action(self.level, self.in_console, line)? {
            PromptAction::Nothing => {}
            PromptAction::Say(text) => print!("{text}"),
            PromptAction::Enter(level) => self.level = level,
            PromptAction::Quit => return Ok(Ran::Quit),
            PromptAction::Cpu(cmd) | PromptAction::Hio(Step::Window(Cmd::Cpu(cmd))) => {
                if let CpuCmd::Save { .. } | CpuCmd::Restore { .. } = cmd {
                    checkpoint(cli, bus, map, &cmd)?;
                } else {
                    cpu_debug(bus, map, &cmd, elf)?;
                }
                return Ok(match cmd {
                    CpuCmd::Halt { .. }
                    | CpuCmd::Step { .. }
                    | CpuCmd::Reset { halt: true, .. } => Ran::Halted,
                    CpuCmd::Resume { .. } | CpuCmd::Reset { halt: false, .. } => Ran::Resumed,
                    // Both halt every hart, and leave them so unless asked.
                    CpuCmd::Save { resume, .. } | CpuCmd::Restore { resume, .. } => {
                        if resume {
                            Ran::Resumed
                        } else {
                            Ran::Halted
                        }
                    }
                    _ => Ran::Done,
                });
            }
            PromptAction::Hio(step) => {
                let reset = matches!(step, Step::Window(Cmd::Reset { .. }));
                run_step(cli, bus, map, step, self.pages.as_mut())?;
                if reset {
                    return Ok(Ran::Resumed);
                }
            }
        }
        Ok(Ran::Done)
    }
}

/// Reads a line at `level`. A level's name moves there (`cpu`, `hio`; `up`
/// is `hio` too), and a line that starts with it runs there once. `help`
/// lists what a level takes.
fn prompt_action(level: Level, in_console: bool, line: &str) -> Result<PromptAction, String> {
    use clap::Parser;

    #[derive(Parser)]
    #[command(name = "", no_binary_name = true)]
    struct CpuLine {
        #[command(subcommand)]
        cmd: CpuCmd,
    }

    let shown = |e: &clap::Error| {
        matches!(
            e.kind(),
            clap::error::ErrorKind::DisplayHelp
                | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        )
    };
    let mut words: Vec<&str> = line.split_whitespace().collect();
    let Some(&first) = words.first() else {
        return Ok(PromptAction::Nothing);
    };
    if first == "hio" {
        if words.len() == 1 {
            return Ok(PromptAction::Enter(Level::Top));
        }
        // A line from the shell, or one top-level line from `(hio cpu)`.
        return prompt_action(Level::Top, in_console, &words[1..].join(" "));
    }
    let level = if level == Level::Top && first == "cpu" && words.len() > 1 {
        // `cpu halt` at `(hio)` runs as `halt` at `(hio cpu)`, which also
        // gives it the ELF's symbols.
        words.remove(0);
        Level::Cpu
    } else {
        level
    };
    let first = words[0];
    let line = &words.join(" ");
    if words.len() == 1 {
        match (level, first) {
            (Level::Top, "help") => {
                return Ok(PromptAction::Say(format!(
                    "{}\nLines are as in a procedure file. `cpu` goes to the CPU commands; \
                     `help <command>` says more.\n",
                    command_list()
                )));
            }
            (Level::Top, "cpu") => return Ok(PromptAction::Enter(Level::Cpu)),
            (Level::Cpu, "up") => return Ok(PromptAction::Enter(Level::Top)),
            (Level::Cpu, "cpu") => return Ok(PromptAction::Nothing),
            (_, "exit") if in_console => {
                return Err("Ctrl-A c goes back to the console; Ctrl-A x leaves.".to_string());
            }
            (_, "exit") => return Ok(PromptAction::Quit),
            _ => {}
        }
    }
    let busy = |what: &str| -> Result<PromptAction, String> {
        Err(if in_console {
            "the console is already open: Ctrl-A c goes back to it.".to_string()
        } else {
            format!("`{what}` takes over the terminal; run it on its own, outside the prompt.")
        })
    };
    // The instruction trace goes with the debugger: `trace dump` right
    // after a breakpoint, without `hio`.
    if level == Level::Cpu && first == "trace" {
        return prompt_action(Level::Top, in_console, line);
    }
    match level {
        Level::Top => {
            if let Err(e) = Line::try_parse_from(&words)
                && shown(&e)
            {
                return Ok(PromptAction::Say(e.to_string()));
            }
            Ok(PromptAction::Hio(parse_step(line)?))
        }
        Level::Cpu => match CpuLine::try_parse_from(&words) {
            Ok(parsed) => match parsed.cmd {
                CpuCmd::Boot { .. } | CpuCmd::Console { .. } | CpuCmd::Wait { .. } => busy(first),
                cmd => Ok(PromptAction::Cpu(cmd)),
            },
            Err(e) if shown(&e) => Ok(PromptAction::Say(format!(
                "{}`hio` goes back to the other commands; `hio <line>` runs one of them.\n",
                e
            ))),
            Err(e) => Err(format!(
                "{}\nThese are the `hio cpu` commands; `hio` goes back to the others, \
                 and `hio <line>` runs one of them.",
                e.to_string().trim_end()
            )),
        },
    }
}

/// `hio` with no command: a prompt that keeps the link open, so one command
/// after another costs no reconnection. Lines are those of a procedure file.
/// Read from a pipe, the lines just run, and the first error stops them.
fn shell(cli: &Cli) -> Result<(), String> {
    let help = |e: String| format!("{e}\n`hio --help` lists the commands.");
    let (map_path, map) = find_regs(cli).map_err(help)?;
    let mut bus = open_bus(cli, &map_path, &map).map_err(help)?;
    if !cli.no_verify {
        bus.check_identity(&map)?;
    }
    let mut prompt = Prompt::new(Level::Top, false);
    let ran = prompt_lines(cli, &mut bus, &map, &mut prompt);
    // However the prompt ended: a page must never be freed while the DUT can
    // still reach it.
    let closed = match prompt.pages.as_mut() {
        Some(pages) => pages.close(&mut bus, &map),
        None => Ok(()),
    };
    ran.and(closed)
}

/// The lines of the top prompt, from a pipe or the terminal.
fn prompt_lines(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    prompt: &mut Prompt,
) -> Result<(), String> {
    // SAFETY: a plain query on fd 0.
    if unsafe { libc::isatty(0) } == 0 {
        use std::io::BufRead;
        for (i, line) in std::io::stdin().lock().lines().enumerate() {
            let line = line.map_err(|e| format!("cannot read standard input: {e}"))?;
            let text = line.split('#').next().unwrap_or("").trim();
            let ran = prompt
                .run(text, cli, bus, map, None)
                .map_err(|e| format!("line {}: {line}\n{e}", i + 1))?;
            if ran == Ran::Quit {
                break;
            }
        }
        return Ok(());
    }

    eprintln!(
        "hio: connected to {} ({}, map {:#010x}); `help` lists commands, Ctrl-D leaves",
        map.target.as_deref().unwrap_or("the board"),
        map.dut,
        map.map_hash
    );
    let raw = RawTerminal::enter();
    let mut out = std::io::stdout();
    let mut watch = HaltWatch::new(bus, map, false);
    to_terminal(&raw, &mut out, prompt.text().as_bytes())?;
    loop {
        let keys = raw.keys();
        if keys.is_empty() {
            if watch.poll(bus) {
                raw.pause();
                let stop = stop_line(bus, map, None).unwrap_or_else(|e| e);
                raw.resume();
                let text = format!("\n{stop}\n{}{}", prompt.text(), prompt.edit.line);
                to_terminal(&raw, &mut out, text.as_bytes())?;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        for key in keys {
            // Ctrl-D on an empty line leaves, as in a shell.
            if key == 0x04 && prompt.edit.line.is_empty() {
                to_terminal(&raw, &mut out, b"\n")?;
                return Ok(());
            }
            let mut echo = Vec::new();
            let line = prompt.edit.key(key, &mut echo);
            to_terminal(&raw, &mut out, &echo)?;
            if let Some(line) = line {
                raw.pause();
                let ran = prompt.run(&line, cli, bus, map, None);
                match &ran {
                    Ok(Ran::Halted) => watch.sync(bus),
                    Ok(Ran::Resumed) => watch.running(),
                    _ => {}
                }
                if let Err(e) = &ran {
                    eprintln!("{e}");
                }
                raw.resume();
                if ran == Ok(Ran::Quit) {
                    return Ok(());
                }
                to_terminal(&raw, &mut out, prompt.text().as_bytes())?;
            }
        }
    }
}

/// `cpu mem`: words at a DUT address, four to a line, each line named by
/// the symbol it falls in.
fn mem(
    mem: &mut dyn hns_host::rtt::Memory,
    elf: Option<&hns_host::elf::Elf>,
    place: &str,
    words: Option<u32>,
    write: &[u32],
) -> Result<(), String> {
    /// Words read when a symbol is larger, unless a count is given.
    const MOST: u64 = 256;

    let addr = place_address(place, elf)?;
    let size = elf
        .and_then(|e| e.symbols.iter().find(|s| s.value == addr && s.size > 0))
        .map(|s| s.size.div_ceil(4));
    let count = match (words, write.is_empty()) {
        (_, false) => write.len() as u64,
        (Some(n), true) => u64::from(n.max(1)),
        (None, true) => size.unwrap_or(1).min(MOST),
    };
    if !write.is_empty() {
        let bytes: Vec<u8> = write.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.write(addr, &bytes)?;
    }
    let mut bytes = vec![0; count as usize * 4];
    mem.read(addr, &mut bytes)?;
    for (i, line) in bytes.chunks(16).enumerate() {
        let at = addr + i as u64 * 16;
        let words: Vec<String> = line
            .chunks(4)
            .map(|w| {
                format!(
                    "{:#010x}",
                    u32::from_le_bytes(w.try_into().expect("4 bytes"))
                )
            })
            .collect();
        println!("{at:#010x}{}  {}", symbolize(elf, at), words.join(" "));
    }
    if words.is_none() && write.is_empty() && size.is_some_and(|s| s > MOST) {
        println!("(the first {MOST} words; give a count for more)");
    }
    Ok(())
}

/// Instructions, as `hio cpu disasm` prints them.
///
/// `count` instructions from `from`, read from the memory the DUT fetches
/// from. A line starting a symbol of the ELF gets a `<name>:` heading. The
/// line at `pc` is marked `=>`. Where the ELF holds other bytes at the same
/// address, the line says so: the memory changed after loading, or holds
/// another program.
fn disasm_lines(
    mem: &mut WindowMem,
    elf: Option<&hns_host::elf::Elf>,
    from: u64,
    count: usize,
    end: Option<u64>,
    xlen: u32,
    pc: Option<u64>,
) -> Result<Vec<String>, String> {
    use hns_host::disasm;
    let bytes = mem.read_fetch(from, count * 4)?;
    let mut lines = Vec::new();
    let mut at = 0;
    // The last instruction, for an `auipc` pair.
    let mut last: Option<(u64, disasm::Insn)> = None;
    for n in 0..count {
        if at + 2 > bytes.len() {
            break;
        }
        let addr = from + at as u64;
        if end.is_some_and(|end| addr >= end) {
            break;
        }
        let low = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let len = disasm::length(low);
        if at + len > bytes.len() {
            break;
        }
        let here = &bytes[at..at + len];
        let label = symbolize(elf, addr);
        if !label.is_empty() && (n == 0 || !label.contains('+')) {
            lines.push(format!("{}:", label.trim_start()));
        }
        let insn = disasm::decode(here, addr, xlen);
        let pair = match (&last, &insn) {
            (Some((first_addr, first)), Some(i)) => disasm::auipc_pair(first, *first_addr, i, xlen)
                .map(|t| format!("  # {}{}", word(t, xlen), symbolize(elf, t))),
            _ => None,
        };
        last = insn.clone().map(|i| (addr, i));
        let (raw, text) = match insn {
            Some(i) => {
                let raw = if i.len == 2 {
                    format!("{:04x}    ", i.raw)
                } else {
                    format!("{:08x}", i.raw)
                };
                let target = i
                    .target
                    .map(|t| format!("{}{}", word(t, xlen), symbolize(elf, t)))
                    .unwrap_or_default();
                let pair = pair.unwrap_or_default();
                (
                    raw,
                    format!("{:<8}{}{target}{pair}", i.mnemonic, i.operands),
                )
            }
            None if len == 2 => (format!("{low:04x}    "), format!(".short  {low:#06x}")),
            None => {
                let w = u32::from_le_bytes(here.try_into().expect("4 bytes"));
                (format!("{w:08x}"), format!(".word   {w:#010x}"))
            }
        };
        let mark = if pc == Some(addr) { "=>" } else { "  " };
        let note = match elf.and_then(|e| elf_bytes(e, addr, len)) {
            Some(file) if file != here => format!(
                "    (the ELF has {} here)",
                file.iter()
                    .rev()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            ),
            _ => String::new(),
        };
        lines.push(format!(
            "{mark} {}:  {raw}  {}{note}",
            word(addr, xlen),
            text.trim_end()
        ));
        at += len;
    }
    Ok(lines)
}

/// Where a listing of `place` starts, how many instructions it shows, and
/// where it ends: a whole symbol (up to 64) unless a count is given.
fn disasm_range(
    place: &str,
    count: Option<u32>,
    elf: Option<&hns_host::elf::Elf>,
) -> Result<(u64, usize, Option<u64>), String> {
    let addr = place_address(place, elf)?;
    let sized = elf.and_then(|e| e.symbols.iter().find(|s| s.value == addr && s.size > 0));
    Ok(match (count, sized) {
        (Some(n), _) => (addr, n as usize, None),
        (None, Some(s)) => (addr, 64, Some(s.value + s.size)),
        (None, None) => (addr, 12, None),
    })
}

/// The line of the instruction at `pc`, for a stop report. Nothing when no
/// memory holds it.
fn pc_insn(
    bus: &mut Bus,
    map: &RegisterMap,
    elf: Option<&hns_host::elf::Elf>,
    pc: u64,
    xlen: u32,
) -> Option<String> {
    let mut mem = WindowMem {
        bus,
        map,
        spans: spans(map).ok()?,
    };
    let lines = disasm_lines(&mut mem, elf, pc, 1, None, xlen, Some(pc)).ok()?;
    lines.into_iter().last()
}

/// The bytes a loadable segment of the ELF puts at `addr`, if one does.
fn elf_bytes(elf: &hns_host::elf::Elf, addr: u64, len: usize) -> Option<&[u8]> {
    elf.segments.iter().find_map(|s| {
        let off = addr.checked_sub(s.paddr)? as usize;
        s.bytes.get(off..off + len)
    })
}

/// Where `disasm` starts when it shows the code around `pc`: a few
/// instructions before it, counted from the start of its symbol, since
/// compressed instructions cannot be walked backwards.
fn disasm_start(mem: &mut WindowMem, elf: Option<&hns_host::elf::Elf>, pc: u64) -> u64 {
    /// Instructions shown before the pc.
    const BEFORE: usize = 4;
    /// Bytes walked from the start of the symbol, at most.
    const WALK: u64 = 1024;
    let Some(start) = elf.and_then(|e| {
        e.symbols
            .iter()
            .filter(|s| s.size > 0 && s.value <= pc && pc < s.value + s.size)
            .min_by_key(|s| s.size)
            .map(|s| s.value)
    }) else {
        return pc;
    };
    let start = start.max(pc.saturating_sub(WALK));
    let Ok(bytes) = mem.read_fetch(start, (pc - start) as usize) else {
        return pc;
    };
    let mut seen = Vec::new();
    let mut at = 0;
    while at + 2 <= bytes.len() {
        seen.push(start + at as u64);
        at += hns_host::disasm::length(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    }
    // Walking from the middle of a function may be out of step; then show
    // from the pc.
    if start + at as u64 != pc {
        return pc;
    }
    seen.len().checked_sub(BEFORE).map_or(start, |i| seen[i])
}

/// An address typed as a number or a symbol. A Rust symbol may be named as
/// it reads (`hello::main`) or by its last part (`main`) when that is unique.
fn place_address(place: &str, elf: Option<&hns_host::elf::Elf>) -> Result<u64, String> {
    if let Ok(addr) = parse_u64(place) {
        return Ok(addr);
    }
    let Some(elf) = elf else {
        return Err(format!(
            "`{place}` is not an address, and there is no ELF to look it up in. \
             Give an address, or the program with --elf."
        ));
    };
    let readable = |name: &str| format!("{:#}", rustc_demangle::demangle(name));
    let exact: Vec<_> = elf
        .symbols
        .iter()
        .filter(|s| s.name == place || readable(&s.name) == place)
        .collect();
    let found = if exact.is_empty() {
        elf.symbols
            .iter()
            .filter(|s| readable(&s.name).ends_with(&format!("::{place}")))
            .collect()
    } else {
        exact
    };
    let mut addrs: Vec<u64> = found.iter().map(|s| s.value).collect();
    addrs.dedup();
    match addrs.as_slice() {
        [addr] => Ok(*addr),
        [] => Err(format!("the ELF has no symbol `{place}`.")),
        _ => Err(format!(
            "`{place}` names several symbols: {}. Give the whole name.",
            found
                .iter()
                .map(|s| readable(&s.name))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// ` <name+0x1c>` for an address inside a symbol of the ELF, or nothing.
///
/// A sized symbol that holds the address wins; a label without a size only
/// names its own address. Assembler locals (`.L…`), mapping symbols (`$x`)
/// and plain numbers (`SHN_ABS`) name nothing a reader looks for.
fn symbolize(elf: Option<&hns_host::elf::Elf>, addr: u64) -> String {
    let Some(elf) = elf else {
        return String::new();
    };
    let named = || {
        elf.symbols
            .iter()
            .filter(|s| !s.name.is_empty() && !s.name.starts_with(['.', '$']) && !s.absolute)
    };
    let inside = named()
        .filter(|s| s.size > 0 && s.value <= addr && addr < s.value + s.size)
        .min_by_key(|s| s.size)
        .or_else(|| named().find(|s| s.value == addr));
    let Some(s) = inside else {
        return String::new();
    };
    // `{:#}` leaves out the hash that Rust adds to every name.
    let name = format!("{:#}", rustc_demangle::demangle(&s.name));
    match addr - s.value {
        0 => format!(" <{name}>"),
        off => format!(" <{name}+{off:#x}>"),
    }
}

/// Notices the hart halting by itself, at a breakpoint, while the console or
/// the prompt waits for keys. It reads `dmstatus` every so many idle rounds,
/// and only on a design with a Debug Module.
struct HaltWatch {
    base: Option<u32>,
    halted: bool,
    rounds: u32,
    /// Idle rounds between looks.
    every: u32,
    /// This halt was looked at for a semihosting call, and was not one.
    examined: bool,
}

impl HaltWatch {
    /// Idle rounds between looks; a round sleeps 5 to 10 ms. With `every`
    /// look, for a program that calls the host and waits on each answer.
    fn new(bus: &mut Bus, map: &RegisterMap, every: bool) -> Self {
        let mut watch = HaltWatch {
            base: dmi_base(map, None).ok(),
            halted: false,
            rounds: 0,
            every: if every { 1 } else { 20 },
            examined: false,
        };
        watch.sync(bus);
        watch
    }

    fn halted_now(bus: &mut Bus, base: u32) -> Result<bool, String> {
        use hns_host::dm::{Dmi, Op, reg};
        let status = WindowDmi {
            bus,
            base,
            pauses: Vec::new(),
        }
        .run(&[Op::Read(reg::DMSTATUS)])?[0];
        Ok(hns_host::dm::all_halted(status))
    }

    /// After a resume: a halt from here on is news, even one that came
    /// before the next look.
    fn running(&mut self) {
        self.halted = false;
    }

    /// Takes the state as it is now, so a halt someone typed is not news.
    fn sync(&mut self, bus: &mut Bus) {
        if let Some(base) = self.base
            && let Ok(halted) = Self::halted_now(bus, base)
        {
            self.halted = halted;
        }
    }

    /// True when the hart has halted since the last look.
    fn poll(&mut self, bus: &mut Bus) -> bool {
        self.look(bus).is_some_and(|news| news)
    }

    /// On a look: `Some(news)` while the hart is halted, where `news` says it
    /// halted since the last look. `None` while it runs, or between looks.
    fn look(&mut self, bus: &mut Bus) -> Option<bool> {
        let base = self.base?;
        self.rounds += 1;
        if !self.rounds.is_multiple_of(self.every) {
            return None;
        }
        let halted = Self::halted_now(bus, base).ok()?;
        let news = halted && !self.halted;
        self.halted = halted;
        if !halted {
            self.examined = false;
        }
        halted.then_some(news)
    }
}

/// Answers the semihosting call hart 0 is halted on, and lets it go on.
/// `None` when it is halted for another reason.
fn semihosting_call(
    mem: &mut WindowMem,
    started: std::time::Instant,
) -> Result<
    Option<(
        hns_host::semihosting::Outcome,
        hns_host::semihosting::Output,
    )>,
    String,
> {
    use hns_host::dm::{Debug, Reg};
    use hns_host::rtt::Memory;
    use hns_host::semihosting::{Outcome, Output, SEQUENCE, serve};

    let base = dmi_base(mem.map, None)?;
    let pc = Reg::parse("pc").expect("pc is a name");
    let (at, op, param, xlen) = {
        let mut dm = Debug::attach(WindowDmi::new(mem.bus, mem.map, base), 0)?;
        if dm.cause()? != 1 {
            return Ok(None);
        }
        let at = dm.read_reg(pc)?;
        (
            at,
            dm.read_reg(Reg::Gpr(10))?,
            dm.read_reg(Reg::Gpr(11))?,
            dm.xlen()?,
        )
    };
    let mut code = [0u8; 12];
    if at < 4 || mem.read(at - 4, &mut code).is_err() {
        return Ok(None);
    }
    let words: Vec<u32> = code
        .chunks(4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("4 bytes")))
        .collect();
    if words != SEQUENCE {
        return Ok(None);
    }
    let mut said = Output::default();
    let outcome = serve(mem, op, param, xlen, started, &mut said)?;
    if let Outcome::Return(value) = outcome {
        let mut dm = Debug::attach(WindowDmi::new(mem.bus, mem.map, base), 0)?;
        dm.write_reg(Reg::Gpr(10), value)?;
        // On to the `srai` after the `ebreak`, which does nothing.
        dm.write_reg(pc, at + 4)?;
        dm.resume()?;
    }
    Ok(Some((outcome, said)))
}

/// "hart 0 halted at pc ... (why)" for hart 0.
fn stop_line(
    bus: &mut Bus,
    map: &RegisterMap,
    elf: Option<&hns_host::elf::Elf>,
) -> Result<String, String> {
    use hns_host::dm::Stop;
    use hns_host::dm::{Debug, Reg};
    let base = dmi_base(map, None)?;
    let mut dm = Debug::attach(WindowDmi::new(bus, map, base), 0)?;
    let pc = dm.read_reg(Reg::parse("pc").expect("pc is a name"))?;
    let xlen = dm.xlen()?;
    let at = |addr: u64| format!("{}{}", word(addr, xlen), symbolize(elf, addr));
    let why = match dm.stop()? {
        Stop::Trap { cause, mepc, mtval } => {
            return Ok(format!(
                "hart 0 trapped: {} at {} (mtval {}); halted at the handler, pc {}",
                hns_host::dm::exception_text(cause),
                at(mepc),
                word(mtval, xlen),
                at(pc)
            ));
        }
        Stop::Breakpoint => "breakpoint",
        Stop::Request => "halt request",
        Stop::Step => "single step",
        Stop::Ebreak => "ebreak",
        Stop::Reset => "halt at reset",
        Stop::Trigger => "trigger",
        Stop::Other(cause) => hns_host::dm::cause_text(cause),
    };
    let mut text = format!("hart 0 halted at pc {} ({why})", at(pc));
    if let Some(line) = pc_insn(bus, map, elf, pc, xlen) {
        text.push('\n');
        text.push_str(&line);
    }
    Ok(text)
}

/// "catching: ..." for the faults the exception trigger takes.
fn catching(causes: u64) -> String {
    if causes == 0 {
        return "not catching faults".to_string();
    }
    let names: Vec<&str> = (0..64)
        .filter(|c| causes & (1 << c) != 0)
        .map(hns_host::dm::exception_text)
        .collect();
    format!("catching: {}", names.join(", "))
}

/// The DMI registers of a `dmi` region, reached through the window.
struct WindowDmi<'a> {
    bus: &'a mut Bus,
    base: u32,
    /// The `pause` registers of the instruction traces, set while the hart
    /// is halted.
    pauses: Vec<u32>,
}

impl<'a> WindowDmi<'a> {
    fn new(bus: &'a mut Bus, map: &RegisterMap, base: u32) -> WindowDmi<'a> {
        WindowDmi {
            bus,
            base,
            pauses: trace_pauses(map),
        }
    }
}

/// The `pause` registers of the traces that record instructions (`rvfi`).
/// A trace of something else goes on while the hart is halted.
fn trace_pauses(map: &RegisterMap) -> Vec<u32> {
    map.traces
        .iter()
        .filter(|t| t.format.as_deref() == Some("rvfi"))
        .filter_map(|t| role_of(map, &t.name, "pause"))
        .map(|r| r.offset as u32)
        .collect()
}

impl hns_host::dm::Dmi for WindowDmi<'_> {
    fn hart_runs(&mut self, runs: bool) -> Result<(), String> {
        if self.pauses.is_empty() {
            return Ok(());
        }
        let mut b = Batch::new();
        for pause in &self.pauses {
            b.write(*pause, u32::from(!runs));
        }
        self.bus.run(&b)?;
        Ok(())
    }

    fn run(&mut self, ops: &[hns_host::dm::Op]) -> Result<Vec<u32>, String> {
        use hns_host::dm::Op;
        // Not replayable: a Debug Module read can change state.
        let mut b = Batch::new();
        let mut reads = Vec::new();
        for op in ops {
            match *op {
                Op::Read(reg) => reads.push(b.read(self.base + reg * 4)),
                Op::Write(reg, value) => {
                    b.write(self.base + reg * 4, value);
                }
            }
        }
        let got = self.bus.run(&b)?;
        Ok(reads.into_iter().map(|h| got[h]).collect())
    }
}

/// Where the Debug Module is: the region of kind `dmi`.
fn dmi_base(map: &RegisterMap, bundle: Option<&str>) -> Result<u32, String> {
    dmi_region(map, bundle).map(|(_, base)| base)
}

/// The `dmi` bundle and where it is in the window.
fn dmi_region(map: &RegisterMap, bundle: Option<&str>) -> Result<(String, u32), String> {
    let found: Vec<_> = map
        .regions
        .iter()
        .filter(|r| r.kind.as_deref() == Some("dmi"))
        .collect();
    let names = || {
        found
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let region = match (bundle, found.as_slice()) {
        (_, []) => {
            return Err(
                "this design has no Debug Module: regs.json has no region of kind `dmi`.\n\
                 Give the DUT's DMI a bundle with `backing = \"dmi\"`, then generate and \
                 synthesize again."
                    .to_string(),
            );
        }
        (None, [only]) => *only,
        (None, _) => {
            return Err(format!(
                "this design has several Debug Modules ({}). Name one with --dmi.",
                names()
            ));
        }
        (Some(name), _) => *found
            .iter()
            .find(|r| r.name == name)
            .ok_or_else(|| format!("no Debug Module is called `{name}`. There is: {}.", names()))?,
    };
    Ok((region.name.clone(), region.window_base as u32))
}

/// A part of a harness memory that `cpu save` keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SaveRange {
    bundle: String,
    /// The DUT address of its first byte.
    addr: u64,
    len: u64,
}

/// The parts of memory to save: the ones asked for (`<bundle>` or
/// `<bundle>:<offset>:<size>`), or every memory. Without a choice, a memory
/// the DUT only reads is left out where one it writes holds the same
/// addresses: that one holds the program's view.
fn save_ranges(
    map: &RegisterMap,
    spans: &[Span],
    asked: &[String],
) -> Result<Vec<SaveRange>, String> {
    let mut out: Vec<SaveRange> = Vec::new();
    if asked.is_empty() {
        for s in spans {
            let shadowed = !s.dut_writes
                && spans.iter().any(|o| {
                    o.dut_writes && o.base < s.base + s.bytes && s.base < o.base + o.bytes
                });
            if !shadowed {
                out.push(SaveRange {
                    bundle: s.bundle.clone(),
                    addr: s.base,
                    len: s.bytes,
                });
            }
        }
    }
    for text in asked {
        let mut parts = text.split(':');
        let bundle = parts.next().unwrap_or_default();
        let span = spans.iter().find(|s| s.bundle == bundle).ok_or_else(|| {
            format!(
                "--range {text}: there is no memory `{bundle}`. The memories are at:\n{}",
                span_list(spans)
            )
        })?;
        let (off, len) = match (parts.next(), parts.next(), parts.next()) {
            (None, ..) => (0, span.bytes),
            (Some(off), Some(len), None) => (parse_u64(off)?, parse_u64(len)?),
            _ => {
                return Err(format!(
                    "--range {text}: write `<bundle>` or `<bundle>:<offset>:<size>`, such as \
                     `{bundle}:0:1M`."
                ));
            }
        };
        if len == 0 || off.checked_add(len).is_none_or(|end| end > span.bytes) {
            return Err(format!(
                "--range {text} does not fit in `{bundle}`, which holds {:#x} bytes. Give an \
                 offset into the memory and a size above 0 that end inside it.",
                span.bytes
            ));
        }
        let entry = mem_port(map, bundle)?.entry_bytes() as u64;
        if off % entry != 0 || len % entry != 0 {
            return Err(format!(
                "--range {text}: `{bundle}` is read {entry} bytes at a time, so the offset and \
                 the size must be multiples of {entry}."
            ));
        }
        out.push(SaveRange {
            bundle: bundle.to_string(),
            addr: span.base + off,
            len,
        });
    }
    out.sort_by_key(|r| r.addr);
    for pair in out.windows(2) {
        if pair[0].addr + pair[0].len > pair[1].addr {
            return Err(format!(
                "`{}` and `{}` overlap at {:#x}. The saved image is by address, so one \
                 address can be saved once: pick one of them with --range.",
                pair[0].bundle, pair[1].bundle, pair[1].addr
            ));
        }
    }
    Ok(out)
}

/// Reads a saved range a piece at a time and hands each piece to `out` with
/// its DUT address: by the card if it has the memory, else the window.
fn read_range(
    cli: &Cli,
    mem: &mut WindowMem,
    r: &SaveRange,
    mut out: impl FnMut(u64, &[u8]) -> Result<(), String>,
) -> Result<&'static str, String> {
    let span_base = mem
        .spans
        .iter()
        .find(|s| s.bundle == r.bundle)
        .map(|s| s.base)
        .ok_or_else(|| format!("no memory named `{}`", r.bundle))?;
    let port = mem_port(mem.map, &r.bundle)?;
    let master = mem.bus.master();
    let chosen = route(
        mem.map, master, "cpu save", &r.bundle, &port, r.len, DMA_ABOVE, None,
    )?;
    let entry = port.entry_bytes() as u64;
    let card = match chosen {
        Route::Card { .. } => open_route(mem.bus, mem.map, cli, chosen)?,
        Route::Window { .. } => None,
    };
    let Some(mut mover) = card else {
        // About a megabyte a batch, in whole entries.
        let per = (1 << 20) / entry;
        let first = (r.addr - span_base) / entry;
        let count = r.len / entry;
        let mut e = 0;
        while e < count {
            let n = (count - e).min(per);
            let bytes =
                mem.read_entries(&r.bundle, (first + e) as usize, (first + e + n) as usize)?;
            out(r.addr + e * entry, &bytes)?;
            e += n;
        }
        return Ok("through the window");
    };
    let result = (|| -> Result<(), String> {
        let off = r.addr - span_base;
        let chunk = mover.chunk as u64;
        let mut done = 0;
        while done < r.len {
            let n = (r.len - done).min(chunk);
            let next = Some(done + n)
                .filter(|&d| d < r.len && r.len - d >= n)
                .map(|d| off + d);
            let got = mover.fetch(mem.bus, mem.map, off + done, n as usize, next)?;
            out(r.addr + done, got)?;
            done += n;
        }
        mover.report_losses(mem.bus, mem.map)
    })();
    close_mover(Some(mover), mem.bus, mem.map, result)?;
    Ok("by the card")
}

/// Bytes in a page `cpu save` leaves out of the image when it is all zero.
const SAVE_PAGE: usize = 4096;

/// `cpu save` and `cpu restore`.
fn checkpoint(cli: &Cli, bus: &mut Bus, map: &RegisterMap, cmd: &CpuCmd) -> Result<(), String> {
    match cmd {
        CpuCmd::Save {
            dir,
            range,
            sba,
            resume,
            dmi,
        } => cpu_save(cli, bus, map, dir, range, *sba, *resume, dmi.as_deref()),
        CpuCmd::Restore { dir, resume, dmi } => {
            cpu_restore(cli, bus, map, dir, *resume, dmi.as_deref())
        }
        _ => unreachable!("only save and restore come here"),
    }
}

fn write_error(file: &std::path::Path, err: impl std::fmt::Display) -> String {
    format!("cannot write {}: {err}", file.display())
}

#[allow(clippy::too_many_arguments)]
fn cpu_save(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    dir: &std::path::Path,
    asked: &[String],
    sba: bool,
    resume: bool,
    dmi: Option<&str>,
) -> Result<(), String> {
    use hns_host::checkpoint::{self as ck, Hex};
    use hns_host::dm::Debug;

    // Everything that can be wrong is found before the board is touched.
    let (dmi_name, base) = dmi_region(map, dmi)?;
    let desc = map.checkpoint.get(&dmi_name).cloned().unwrap_or_default();
    let spans = spans(map)?;
    let ranges = save_ranges(map, &spans, asked)?;
    if dir.exists()
        && std::fs::read_dir(dir)
            .map_err(|e| read_error(dir, e))?
            .next()
            .is_some()
    {
        return Err(format!(
            "{} is not empty. Save into a new directory, so an older checkpoint is never \
             mixed with this one.",
            dir.display()
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| write_error(dir, e))?;

    let started = std::time::Instant::now();
    let (harts, states, mmio, regions) = {
        let mut dm = Debug::attach(WindowDmi::new(bus, map, base), 0)?;
        let harts = dm.halt_all()?;
        let mut states = Vec::new();
        for hart in 0..harts {
            dm.select(hart)?;
            let (state, notes) = ck::save_hart(&mut dm, &desc.csrs)?;
            for note in notes {
                println!("note: hart {hart}: {note}");
            }
            println!(
                "  hart {hart}: pc {:#x}, {} CSRs{}",
                state.pc.map_or(0, |pc| pc.0),
                state.csr.len(),
                if state.fpr.is_some() {
                    ", FP registers"
                } else {
                    ""
                }
            );
            states.push(state);
        }
        dm.select(0)?;
        let mut mmio = Vec::new();
        for m in &desc.mmio {
            let value = dm.load(m.addr, m.width)?;
            mmio.push(ck::MmioValue {
                name: m.name.clone(),
                addr: Hex(m.addr),
                width: m.width,
                value: Hex(value),
            });
        }
        let mut regions = Vec::new();
        for r in &desc.region {
            let mut bytes = Vec::with_capacity(r.size as usize);
            for at in (0..r.size).step_by(4) {
                let word = dm.load(r.addr + at, 32)? as u32;
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            let file = dir.join(format!("{}.bin", r.name));
            std::fs::write(&file, &bytes).map_err(|e| write_error(&file, e))?;
            regions.push(ck::Range {
                name: r.name.clone(),
                addr: Hex(r.addr),
                size: Hex(r.size),
            });
        }
        if !desc.flush.is_empty() {
            for hart in 0..harts {
                dm.select(hart)?;
                dm.exec(&desc.flush)
                    .map_err(|e| format!("checkpoint.flush on hart {hart}: {e}"))?;
            }
            dm.select(0)?;
        }
        (harts, states, mmio, regions)
    };
    println!(
        "{harts} hart(s) halted and saved, {} device register(s), {} region(s)",
        mmio.len(),
        regions.len()
    );

    let wide =
        states.iter().any(|s| s.xlen == 64) || ranges.iter().any(|r| r.addr + r.len > 1 << 32);
    let image = dir.join("memory.elf");
    let file = std::fs::File::create(&image).map_err(|e| write_error(&image, e))?;
    let mut elf = hns_host::elf::Writer::new(std::io::BufWriter::new(file), wide)
        .map_err(|e| write_error(&image, e))?;
    let mut kept = 0u64;
    let mut keep = |addr: u64, bytes: &[u8]| -> Result<(), String> {
        for (i, page) in bytes.chunks(SAVE_PAGE).enumerate() {
            if page.iter().any(|b| *b != 0) {
                elf.push(addr + (i * SAVE_PAGE) as u64, page)
                    .map_err(|e| write_error(&image, e))?;
                kept += page.len() as u64;
            }
        }
        Ok(())
    };
    let mut memory = Vec::new();
    for r in &ranges {
        let at = std::time::Instant::now();
        let how = if sba {
            let mut sb = hns_host::dm::SystemBus::open(WindowDmi::new(bus, map, base))?;
            let mut done = 0;
            while done < r.len {
                let n = (r.len - done).min(SAVE_PAGE as u64);
                let mut buf = vec![0; n as usize];
                hns_host::rtt::Memory::read(&mut sb, r.addr + done, &mut buf)?;
                keep(r.addr + done, &buf)?;
                done += n;
            }
            "through the system bus"
        } else {
            let mut mem = WindowMem {
                bus,
                map,
                spans: spans.clone(),
            };
            read_range(cli, &mut mem, r, &mut keep)?
        };
        println!(
            "  {:#012x} <- {}  {} bytes in {} ({how})",
            r.addr,
            r.bundle,
            r.len,
            took_and_rate(r.len, at.elapsed())
        );
        memory.push(ck::Range {
            name: r.bundle.clone(),
            addr: Hex(r.addr),
            size: Hex(r.len),
        });
    }
    drop(keep);
    let segments = elf.finish().map_err(|e| write_error(&image, e))?;

    let saved = ck::File {
        format: ck::FORMAT,
        hio: env!("HNS_VERSION").to_string(),
        dut: map.dut.clone(),
        map_hash: Hex(map.map_hash.into()),
        dmi: dmi_name,
        harts: states,
        mmio,
        memory,
        region: regions,
    };
    let json = dir.join("checkpoint.json");
    let text = serde_json::to_string_pretty(&saved).map_err(|e| write_error(&json, e))?;
    std::fs::write(&json, text + "\n").map_err(|e| write_error(&json, e))?;
    println!(
        "saved to {} in {:.2} s: {kept} bytes of memory in {segments} segment(s), the rest zero",
        dir.display(),
        started.elapsed().as_secs_f64()
    );
    if resume {
        let mut dm = Debug::attach(WindowDmi::new(bus, map, base), 0)?;
        dm.resume_all(harts)?;
        println!("resumed");
    }
    Ok(())
}

fn cpu_restore(
    cli: &Cli,
    bus: &mut Bus,
    map: &RegisterMap,
    dir: &std::path::Path,
    resume: bool,
    dmi: Option<&str>,
) -> Result<(), String> {
    use hns_host::checkpoint as ck;
    use hns_host::dm::Debug;

    let json = dir.join("checkpoint.json");
    let text = std::fs::read_to_string(&json).map_err(|e| read_error(&json, e))?;
    let saved: ck::File = serde_json::from_str(&text)
        .map_err(|e| format!("{} cannot be read: {e}", json.display()))?;
    if saved.format != ck::FORMAT {
        return Err(format!(
            "{} has format {}, and this hio reads {}. Restore it with the hio that saved it \
             ({}).",
            json.display(),
            saved.format,
            ck::FORMAT,
            saved.hio
        ));
    }
    if saved.dut != map.dut || saved.map_hash.0 != u64::from(map.map_hash) {
        return Err(format!(
            "the checkpoint was taken on another harness (`{}`, map hash {:#010x}); this one is \
             `{}` ({:#010x}). Its memories and its core may differ, so it is not restored.\n\
             Use the regs.json and the bitstream it was saved with.",
            saved.dut, saved.map_hash.0, map.dut, map.map_hash
        ));
    }
    let saved_dmi = (!saved.dmi.is_empty()).then_some(saved.dmi.as_str());
    let (dmi_name, base) = dmi_region(map, dmi.or(saved_dmi))?;
    let desc = map.checkpoint.get(&dmi_name).cloned().unwrap_or_default();
    let mut listed = std::collections::BTreeSet::new();
    for state in &saved.harts {
        ck::check_hart(state).map_err(|e| format!("{}: {e}", json.display()))?;
        if !listed.insert(state.hart) {
            return Err(format!(
                "{}: hart {} is given twice.",
                json.display(),
                state.hart
            ));
        }
    }
    // Without memory ranges there is no image to read.
    let elf = if saved.memory.is_empty() {
        hns_host::elf::Elf::default()
    } else {
        let image = dir.join("memory.elf");
        let raw = std::fs::read(&image).map_err(|e| read_error(&image, e))?;
        hns_host::elf::Elf::parse(&raw)?
    };
    let mut regions = Vec::new();
    for r in &saved.region {
        let file = dir.join(format!("{}.bin", r.name));
        let bytes = std::fs::read(&file).map_err(|e| read_error(&file, e))?;
        if bytes.len() as u64 != r.size.0 {
            return Err(format!(
                "{} holds {} bytes, and checkpoint.json says {:#x}.",
                file.display(),
                bytes.len(),
                r.size.0
            ));
        }
        regions.push((r.addr.0, bytes));
    }
    let spans = spans(map)?;
    for r in &saved.memory {
        if !spans
            .iter()
            .any(|s| s.bundle == r.name && s.covers(r.addr.0, r.size.0))
        {
            return Err(format!(
                "the checkpoint holds {:#x}..{:#x} of `{}`, and no such memory holds it here. \
                 The memories are at:\n{}",
                r.addr.0,
                r.addr.0 + r.size.0,
                r.name,
                span_list(&spans)
            ));
        }
    }

    let started = std::time::Instant::now();
    let harts = {
        let mut dm = Debug::attach(WindowDmi::new(bus, map, base), 0)?;
        let harts = dm.halt_all()?;
        if let Some(state) = saved.harts.iter().find(|s| s.hart >= harts) {
            return Err(format!(
                "the checkpoint has hart {}, and this Debug Module has {harts} hart(s).",
                state.hart
            ));
        }
        // The cache drops what it holds, so the memory written next is what
        // the harts see.
        if !desc.flush.is_empty() {
            for hart in 0..harts {
                dm.select(hart)?;
                dm.exec(&desc.flush)
                    .map_err(|e| format!("checkpoint.flush on hart {hart}: {e}"))?;
            }
        }
        harts
    };

    for span in &spans {
        if saved.memory.iter().any(|r| r.name == span.bundle) {
            calibrated(bus, map, &span.bundle)?;
        }
    }
    let mut mem = WindowMem { bus, map, spans };
    for r in &saved.memory {
        let at = std::time::Instant::now();
        let (from, to) = (r.addr.0, r.addr.0 + r.size.0);
        // In address order: the image's bytes, and zeros between them.
        let mut pieces: Vec<(u64, Option<&[u8]>, u64)> = Vec::new();
        let mut cursor = from;
        let mut segments: Vec<&hns_host::elf::Segment> = elf
            .segments
            .iter()
            .filter(|s| s.paddr < to && s.paddr + s.bytes.len() as u64 > from)
            .collect();
        segments.sort_by_key(|s| s.paddr);
        for seg in segments {
            let start = seg.paddr.max(from);
            let end = (seg.paddr + seg.bytes.len() as u64).min(to);
            if start > cursor {
                pieces.push((cursor, None, start - cursor));
            }
            let bytes = &seg.bytes[(start - seg.paddr) as usize..(end - seg.paddr) as usize];
            pieces.push((start, Some(bytes), end - start));
            cursor = end;
        }
        if cursor < to {
            pieces.push((cursor, None, to - cursor));
        }
        let port = mem_port(map, &r.name)?;
        let chosen = route(
            map,
            mem.bus.master(),
            "cpu restore",
            &r.name,
            &port,
            r.size.0,
            DMA_WRITE_ABOVE,
            None,
        )?;
        let mut card = match chosen {
            Route::Card { .. } => {
                open_route(mem.bus, map, cli, chosen)?.map(|m| (r.name.clone(), m))
            }
            Route::Window { .. } => None,
        };
        const PIECE: u64 = 64 << 20;
        let result = (|| -> Result<(), String> {
            for (addr, bytes, len) in &pieces {
                let mut done = 0;
                while done < *len {
                    let n = (len - done).min(PIECE);
                    let fill = match bytes {
                        Some(b) => Fill::Bytes(&b[done as usize..(done + n) as usize]),
                        None => Fill::Zeros(n as usize),
                    };
                    boot_write(&mut mem, &mut card, addr + done, fill)?;
                    done += n;
                }
            }
            if let Some((_, mover)) = &mut card {
                mover.report_losses(mem.bus, map)?;
            }
            Ok(())
        })();
        let how = if card.is_some() {
            "by the card"
        } else {
            "through the window"
        };
        close_mover(card.map(|(_, m)| m), mem.bus, map, result)?;
        println!(
            "  {:#012x} -> {}  {} bytes in {} ({how})",
            r.addr.0,
            r.name,
            r.size.0,
            took_and_rate(r.size.0, at.elapsed())
        );
    }

    let mut dm = Debug::attach(WindowDmi::new(mem.bus, map, base), 0)?;
    for (addr, bytes) in &regions {
        for (i, word) in bytes.chunks(4).enumerate() {
            let mut w = [0u8; 4];
            w[..word.len()].copy_from_slice(word);
            dm.store(addr + 4 * i as u64, 32, u32::from_le_bytes(w).into())?;
        }
    }
    for m in &saved.mmio {
        dm.store(m.addr.0, m.width, m.value.0)?;
    }
    for state in &saved.harts {
        dm.select(state.hart)?;
        for note in ck::restore_hart(&mut dm, state)? {
            println!("note: hart {}: {note}", state.hart);
        }
    }
    dm.select(0)?;
    println!(
        "restored {} hart(s), {} device register(s), {} region(s) in {:.2} s",
        saved.harts.len(),
        saved.mmio.len(),
        saved.region.len(),
        started.elapsed().as_secs_f64()
    );
    if resume {
        dm.resume_all(harts)?;
        println!("resumed");
    }
    Ok(())
}

/// What `cpu ipc` prints about one run, without the PC.
fn ipc_report(m: &hns_host::dm::Measured, secs: f64) -> String {
    let mut out = format!("cycles    {}\ninstret   {}\n", m.cycles, m.instret);
    if m.cycles > 0 && m.instret > 0 {
        out.push_str(&format!(
            "IPC       {:.3}  (CPI {:.1})\n",
            m.instret as f64 / m.cycles as f64,
            m.cycles as f64 / m.instret as f64
        ));
    } else {
        out.push_str(
            "IPC       -  (a counter did not move: is the hart in wfi, or does it lack the counters?)\n",
        );
    }
    out.push_str(&format!(
        "over      {secs:.2} s, about {:.1} MHz, {:.2} MIPS",
        m.cycles as f64 / secs / 1e6,
        m.instret as f64 / secs / 1e6
    ));
    if m.inhibit & 0b101 != 0 {
        out.push_str(&format!(
            "\nnote      mcountinhibit was {:#x}; lifted for the run, then put back",
            m.inhibit
        ));
    }
    out
}

/// The `cpu` commands that talk to the Debug Module.
fn cpu_debug(
    bus: &mut Bus,
    map: &RegisterMap,
    cmd: &CpuCmd,
    elf: Option<&hns_host::elf::Elf>,
) -> Result<(), String> {
    use hns_host::dm::{Debug, Reg, reg};

    let args = match cmd {
        CpuCmd::Boot { .. }
        | CpuCmd::Console { .. }
        | CpuCmd::Wait { .. }
        | CpuCmd::Save { .. }
        | CpuCmd::Restore { .. } => {
            unreachable!("boot, console, wait, save and restore are run elsewhere")
        }
        CpuCmd::Info { hart }
        | CpuCmd::Dmi { hart, .. }
        | CpuCmd::Halt { hart }
        | CpuCmd::Resume { hart }
        | CpuCmd::Ipc { hart, .. }
        | CpuCmd::Step { hart, .. }
        | CpuCmd::Regs { hart, .. }
        | CpuCmd::Break { hart, .. }
        | CpuCmd::Mem { hart, .. }
        | CpuCmd::Disasm { hart, .. }
        | CpuCmd::Catch { hart, .. }
        | CpuCmd::Reset { hart, .. } => hart,
    };
    let loaded;
    let elf = match (elf, &args.elf) {
        (Some(elf), _) => Some(elf),
        (None, Some(path)) => {
            let raw = std::fs::read(path).map_err(|e| read_error(path, e))?;
            loaded = hns_host::elf::Elf::parse(&raw)?;
            Some(&loaded)
        }
        (None, None) => None,
    };
    // Memory goes through the window unless asked for the system bus.
    if let CpuCmd::Mem {
        place,
        words,
        write,
        sba,
        ..
    } = cmd
    {
        if *sba {
            let base = dmi_base(map, args.dmi.as_deref())?;
            let mut sb = hns_host::dm::SystemBus::open(WindowDmi::new(bus, map, base))?;
            return mem(&mut sb, elf, place, *words, write);
        }
        let mut window = WindowMem {
            bus,
            map,
            spans: spans(map)?,
        };
        return mem(&mut window, elf, place, *words, write);
    }
    // A listing of a named place needs only the memory and the ELF's width,
    // so it works on a CPU without a Debug Module too.
    let base = match (dmi_base(map, args.dmi.as_deref()), cmd, elf) {
        (Ok(base), _, _) => base,
        (
            Err(_),
            CpuCmd::Disasm {
                place: Some(place),
                count,
                ..
            },
            Some(e),
        ) => {
            let mut mem = WindowMem {
                bus,
                map,
                spans: spans(map)?,
            };
            let (from, n, end) = disasm_range(place, *count, Some(e))?;
            let xlen = if e.wide { 64 } else { 32 };
            for line in disasm_lines(&mut mem, Some(e), from, n, end, xlen, None)? {
                println!("{line}");
            }
            return Ok(());
        }
        (Err(e), _, _) => return Err(e),
    };
    let window = WindowDmi::new(bus, map, base);

    // Raw access needs no attach: it is for when the debugger cannot.
    if let CpuCmd::Dmi {
        reg: name, value, ..
    } = cmd
    {
        let mut window = window;
        let n = reg::parse(name).ok_or_else(|| {
            let names: Vec<&str> = reg::NAMES.iter().map(|(n, _)| *n).collect();
            format!(
                "`{name}` is not a DMI register. Give a number below 0x80, or one of: {}.",
                names.join(", ")
            )
        })?;
        use hns_host::dm::{Dmi, Op};
        match value {
            Some(v) => {
                window.run(&[Op::Write(n, *v)])?;
                println!("{name} ({n:#04x}) <- {v:#010x}");
            }
            None => {
                let v = window.run(&[Op::Read(n)])?[0];
                println!("{name} ({n:#04x}) = {v:#010x}");
            }
        }
        return Ok(());
    }

    let mut dm = Debug::attach(window, args.hart)?;
    let hart = dm.hart();
    // "pc 0x... (cause)" for a halted hart.
    // With the instruction there on a second line, when a memory holds it.
    let stopped = |dm: &mut Debug<WindowDmi>| -> Result<String, String> {
        let pc = dm.read_reg(Reg::parse("pc").expect("pc is a name"))?;
        let cause = hns_host::dm::cause_text(dm.cause()?);
        let xlen = dm.xlen()?;
        let mut text = format!("pc {}{} ({cause})", word(pc, xlen), symbolize(elf, pc));
        if let Some(line) = pc_insn(dm.dmi_mut().bus, map, elf, pc, xlen) {
            text.push('\n');
            text.push_str(&line);
        }
        Ok(text)
    };
    match cmd {
        CpuCmd::Info { .. } => {
            println!("{}", dm.info()?);
            if dm.is_halted()? {
                let misa = dm.read_reg(Reg::parse("misa").expect("misa is a name"))?;
                let xlen = dm.xlen()?;
                let letters: String = ('A'..='Z')
                    .filter(|c| misa & (1 << (*c as u32 - 'A' as u32)) != 0)
                    .collect();
                println!(
                    "isa           RV{xlen}{letters} (misa {})",
                    word(misa, xlen)
                );
                let triggers = dm.triggers()?;
                if triggers.is_empty() {
                    println!("triggers      none");
                }
                for t in triggers {
                    println!("trigger {:<5} {}", t.index, t.type_names().join(", "));
                }
            } else {
                println!("(halt the hart to see its ISA and triggers: `hio cpu halt`)");
            }
        }
        CpuCmd::Halt { .. } => {
            dm.halt()?;
            println!("hart {hart} halted at {}", stopped(&mut dm)?);
        }
        CpuCmd::Resume { .. } => {
            dm.resume()?;
            println!("hart {hart} running");
        }
        CpuCmd::Ipc { time, .. } => {
            if !(time.is_finite() && *time > 0.0) {
                return Err(format!(
                    "--time {time} is not a time: give seconds above 0."
                ));
            }
            let run = std::time::Duration::from_secs_f64(*time);
            let (m, took) = dm.measure(|_| {
                let start = std::time::Instant::now();
                std::thread::sleep(run);
                start.elapsed()
            })?;
            let xlen = dm.xlen()?;
            println!("{}", ipc_report(&m, took.as_secs_f64()));
            println!("last pc   {}{}", word(m.pc, xlen), symbolize(elf, m.pc));
        }
        CpuCmd::Step { count, .. } => {
            for _ in 0..*count {
                dm.step()?;
                println!("{}", stopped(&mut dm)?);
            }
        }
        CpuCmd::Regs { name: None, .. } => {
            let xlen = dm.xlen()?;
            let mut line = String::new();
            for n in 0..32 {
                let v = dm.read_reg(Reg::Gpr(n))?;
                line.push_str(&format!(
                    "{:>4} {:<4} {}  ",
                    format!("x{n}"),
                    hns_host::dm::GPR_NAMES[n as usize],
                    word(v, xlen)
                ));
                if n % 4 == 3 {
                    println!("{}", line.trim_end());
                    line.clear();
                }
            }
            for (name, csr) in hns_host::dm::CSR_NAMES {
                match dm.read_reg(Reg::Csr(*csr)) {
                    Ok(v) => println!("{name:<9} {}", word(v, xlen)),
                    Err(e) => println!("{name:<9} -  ({e})"),
                }
            }
            println!("halted at {}", stopped(&mut dm)?);
        }
        CpuCmd::Regs {
            name: Some(name),
            value,
            ..
        } => {
            let r = Reg::parse(name).ok_or_else(|| {
                format!(
                    "`{name}` is not a register. Give `pc`, a GPR (`a0`, `x10`), \
                     or a CSR by name (`mstatus`) or number (`0x300`)."
                )
            })?;
            if let Some(v) = value {
                dm.write_reg(r, *v)?;
            }
            let v = dm.read_reg(r)?;
            println!("{r} = {}", word(v, dm.xlen()?));
        }
        CpuCmd::Break { place, clear, .. } => {
            let addr = match place {
                Some(place) => Some(place_address(place, elf)?),
                None => None,
            };
            // The triggers are reached first: on a running hart that halts it
            // for a moment, which is also when XLEN can be learnt.
            let (listed, cleared) = match (addr, *clear) {
                (Some(addr), false) => (vec![dm.set_breakpoint(addr)?], None),
                (addr, true) => (Vec::new(), Some((addr, dm.clear_breakpoints(addr)?))),
                (None, false) => (dm.breakpoints()?, None),
            };
            let xlen = dm.xlen()?;
            match cleared {
                Some((Some(_), 0)) => return Err("no breakpoint is set there.".to_string()),
                Some((_, n)) => println!("cleared {n} breakpoint{}", if n == 1 { "" } else { "s" }),
                None if listed.is_empty() => println!("no breakpoints"),
                None => {
                    for b in &listed {
                        println!(
                            "breakpoint {} at {}{}",
                            b.index,
                            word(b.addr, xlen),
                            symbolize(elf, b.addr)
                        );
                    }
                }
            }
        }
        CpuCmd::Catch { clear, .. } => {
            let causes = if *clear { 0 } else { hns_host::dm::FAULTS };
            println!("{}", catching(dm.catch_exceptions(causes)?));
        }
        CpuCmd::Reset { halt, .. } => {
            dm.reset(*halt)?;
            if *halt {
                println!("hart {hart} reset and halted at {}", stopped(&mut dm)?);
            } else {
                println!("hart {hart} reset and running");
            }
        }
        CpuCmd::Disasm { place, count, .. } => {
            let pc = match dm.is_halted()? {
                true => Some(dm.read_reg(Reg::parse("pc").expect("pc is a name"))?),
                false => None,
            };
            let xlen = match (elf, pc) {
                (Some(e), _) => {
                    if e.wide {
                        64
                    } else {
                        32
                    }
                }
                (None, Some(_)) => dm.xlen()?,
                (None, None) => {
                    return Err(
                        "the hart is running, and without the ELF hio does not know \
                                whether it is RV32 or RV64. Halt it, or give the program \
                                with --elf."
                            .to_string(),
                    );
                }
            };
            let mut mem = WindowMem {
                bus: dm.dmi_mut().bus,
                map,
                spans: spans(map)?,
            };
            let (from, n, end) = match place {
                Some(place) => disasm_range(place, *count, elf)?,
                None => {
                    let pc = pc.ok_or(
                        "the hart is running. Halt it to see the code around the pc, \
                         or give a place.",
                    )?;
                    let n = count.map_or(12, |n| n as usize);
                    (disasm_start(&mut mem, elf, pc), n, None)
                }
            };
            for line in disasm_lines(&mut mem, elf, from, n, end, xlen, pc)? {
                println!("{line}");
            }
        }
        CpuCmd::Boot { .. }
        | CpuCmd::Console { .. }
        | CpuCmd::Wait { .. }
        | CpuCmd::Save { .. }
        | CpuCmd::Restore { .. }
        | CpuCmd::Dmi { .. }
        | CpuCmd::Mem { .. } => {
            unreachable!()
        }
    }
    Ok(())
}

/// A register value at the hart's width.
fn word(value: u64, xlen: u32) -> String {
    if xlen == 64 {
        format!("{value:#018x}")
    } else {
        format!("{value:#010x}")
    }
}

/// The terminal in raw mode while it lives: keys arrive one at a time and are
/// not echoed. Without a terminal (a pipe, a test), it does nothing and reads
/// stdin as it comes.
struct RawTerminal {
    saved: Option<libc::termios>,
    raw: Option<libc::termios>,
    /// Reads stdin. Off for `cpu wait`, so a shell loop's stdin is left alone.
    reads: bool,
}

impl RawTerminal {
    /// Leaves the terminal and stdin alone.
    fn detached() -> RawTerminal {
        RawTerminal {
            saved: None,
            raw: None,
            reads: false,
        }
    }

    fn enter() -> RawTerminal {
        // SAFETY: plain calls on fd 0 with a zeroed termios they fill in.
        unsafe {
            let none = RawTerminal {
                saved: None,
                raw: None,
                reads: true,
            };
            if libc::isatty(0) == 0 {
                return none;
            }
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return none;
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(0, libc::TCSAFLUSH, &raw) != 0 {
                return none;
            }
            RawTerminal {
                saved: Some(saved),
                raw: Some(raw),
                reads: true,
            }
        }
    }

    fn active(&self) -> bool {
        self.saved.is_some()
    }

    /// The terminal as it was, for a while. Keys typed meanwhile are kept.
    fn pause(&self) {
        if let Some(saved) = &self.saved {
            // SAFETY: a termios that `enter` read from the same fd.
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, saved);
            }
        }
    }

    /// Raw again after `pause`.
    fn resume(&self) {
        if let Some(raw) = &self.raw {
            // SAFETY: a termios that `enter` made for the same fd.
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, raw);
            }
        }
    }

    /// The bytes waiting on stdin, without blocking.
    fn keys(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.reads {
            return out;
        }
        loop {
            let mut fds = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, no timeout.
            let ready = unsafe { libc::poll(&mut fds, 1, 0) };
            if ready <= 0 || fds.revents & libc::POLLIN == 0 {
                return out;
            }
            let mut buf = [0u8; 64];
            // SAFETY: reads into a local buffer of the given length.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            // SAFETY: restores what `enter` read from the same fd.
            unsafe {
                libc::tcsetattr(0, libc::TCSAFLUSH, saved);
            }
        }
    }
}

/// Takes entries out of a `host_poll_fifo`, oldest first.
///
/// It needs no knowledge of the DUT, only the roles `data` / `level` /
/// `pop`. Reading does not remove an entry; each write to `pop` does. With
/// `text`, each entry is one byte of text, printed as it is.
fn drain(
    bus: &mut Bus,
    map: &RegisterMap,
    bundle: &str,
    max: Option<usize>,
    text: bool,
) -> Result<(), String> {
    let bundles: Vec<&str> = {
        let mut v: Vec<&str> = map
            .registers
            .iter()
            .filter(|r| r.role.as_deref() == Some("data"))
            .filter_map(|r| r.bundle.as_deref())
            .collect();
        v.dedup();
        v
    };
    let missing = |what: &str| {
        format!(
            "`{bundle}` has no `{what}` register, so it cannot be drained.\n\
             Draining needs a bundle backed by `host_poll_fifo`. Bundles that have one \
             here: {}.",
            if bundles.is_empty() {
                "none".to_string()
            } else {
                bundles.join(", ")
            }
        )
    };
    let data = role_of(map, bundle, "data").ok_or_else(|| missing("data"))?;
    let level = role_of(map, bundle, "level").ok_or_else(|| missing("level"))?;
    let pop = role_of(map, bundle, "pop").ok_or_else(|| missing("pop"))?;
    if text && data.width > 8 {
        return Err(format!(
            "`{bundle}` entries are {} bits wide, and --text prints one byte per entry.\n\
             Drop --text to see them as numbers.",
            data.width
        ));
    }

    if let Some(d) = role_of(map, bundle, "drops") {
        let n = rd(bus, d.offset as u32)?;
        if n != 0 {
            // Dropped entries never come out, so the drained count alone
            // cannot show the gap.
            eprintln!("warning: {bundle} has dropped {n} entries since reset");
        }
    }

    let have = rd(bus, level.offset as u32)? as usize;
    let want = max.map_or(have, |m| m.min(have));
    let mut bytes = Vec::new();
    for i in 0..want {
        // One entry's reads and its `pop` share one round trip. Do not batch
        // across entries: a lost batch would lose FIFO contents.
        let mut b = Batch::new();
        let handles: Vec<_> = (0..data.words)
            .map(|w| b.read(data.offset as u32 + 4 * w as u32))
            .collect();
        b.write(pop.offset as u32, 1);
        let got = bus.run(&b)?;
        let words: Vec<u32> = handles.into_iter().map(|h| got[h]).collect();
        if text {
            bytes.push(words[0] as u8);
        } else {
            println!("{i:5}  {}", show(&words));
        }
    }
    if text && !bytes.is_empty() {
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        out.write_all(&ended(bytes))
            .and_then(|()| out.flush())
            .map_err(|e| format!("cannot write the text out: {e}"))?;
    }
    if want < have {
        println!("({} left)", have - want);
    }
    if want == 0 {
        // Print something, or in a script it looks like the line never ran.
        println!("{bundle}: empty");
    }
    Ok(())
}

/// Text from `drain --text`, ending in a newline so that what follows
/// starts on a line of its own.
fn ended(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.last().is_some_and(|&b| b != b'\n') {
        bytes.push(b'\n');
    }
    bytes
}

/// `hio trace`: starts, stops, and reads the ring of a `trace` bundle.
/// `hio count`.
fn count(bus: &mut Bus, map: &RegisterMap, cmd: &CountCmd) -> Result<(), String> {
    let (CountCmd::Start { bundle, .. }
    | CountCmd::Stop { bundle }
    | CountCmd::Status { bundle, .. }) = cmd;
    // Only a `count` has a `cycles` register.
    let names: Vec<&str> = map
        .registers
        .iter()
        .filter(|r| r.role.as_deref() == Some("cycles"))
        .filter_map(|r| r.bundle.as_deref())
        .collect();
    let name = match (bundle, names.as_slice()) {
        (_, []) => {
            return Err("this design has no count: no bundle in Harness.toml has \
                        `backing = \"count\"`."
                .to_string());
        }
        (Some(name), _) if names.contains(&name.as_str()) => name.as_str(),
        (Some(name), _) => {
            return Err(format!(
                "`{name}` is not a count. Counts here: {}.",
                names.join(", ")
            ));
        }
        (None, [only]) => only,
        (None, many) => return Err(format!("say which count: {}.", many.join(", "))),
    };
    let reg = |role: &str| {
        role_of(map, name, role)
            .map(|r| r.offset as u32)
            .ok_or_else(|| {
                format!("regs.json has no `{name}_{role}`. Regenerate it with this veryl-harness.")
            })
    };
    let run = reg("run")?;

    match cmd {
        CountCmd::Start {
            start,
            end,
            halt,
            hart,
            ..
        } => {
            let start = start.unwrap_or(0);
            let end = end.unwrap_or(0);
            let mut b = Batch::new();
            // 0 then 1: a rise starts over, also when it is counting already.
            b.write(run, 0);
            write_wide(&mut b, map, &format!("{name}_start"), start)?;
            write_wide(&mut b, map, &format!("{name}_end"), end)?;
            let halt_on = role_of(map, name, "halt_on");
            match (halt, halt_on) {
                (Some(_), None) => {
                    return Err(format!(
                        "`{name}` cannot halt: its bundle has no `halt` in Harness.toml.\n\
                         Add `halt = \"<the dmi bundle>\"` to [bundle.{name}] and \
                         regenerate the harness."
                    ));
                }
                (Some(at), Some(_)) => {
                    let marks = [
                        (HaltAt::Start, start, "--start"),
                        (HaltAt::End, end, "--end"),
                    ];
                    for (which, value, flag) in marks {
                        if (*at == which || *at == HaltAt::Both) && value == 0 {
                            return Err(format!(
                                "`--halt` at a mark that is not set: give `{flag}`."
                            ));
                        }
                    }
                    let bits = match at {
                        HaltAt::Start => 1,
                        HaltAt::End => 2,
                        HaltAt::Both => 3,
                    };
                    // The harness writes `dmcontrol` once. A Debug Module that is
                    // not active takes only `dmactive` from that write and drops
                    // `haltreq` (as after `cpu boot`), so it is woken up now.
                    let base = dmi_base(map, None)?;
                    let first = match hart {
                        HartChoice::One(n) => *n,
                        HartChoice::All => 0,
                    };
                    let mut dm =
                        hns_host::dm::Debug::attach(WindowDmi::new(bus, map, base), first)?;
                    let value = match hart {
                        HartChoice::One(n) => halt_dmcontrol(*n),
                        HartChoice::All => dm.halt_all_control()?.0,
                    };
                    b.write(reg("halt_on")?, bits);
                    b.write(reg("dmcontrol")?, value);
                }
                (None, Some(_)) => {
                    b.write(reg("halt_on")?, 0);
                }
                (None, None) => {}
            }
            b.write(run, 1);
            bus.run(&b)?;
            let mark = |value: u64| {
                if value == 0 {
                    "none".to_string()
                } else {
                    value.to_string()
                }
            };
            let harts = match hart {
                HartChoice::One(n) => format!("hart {n}"),
                HartChoice::All => "every hart".to_string(),
            };
            let halting = match halt {
                Some(HaltAt::Start) => format!("; halts {harts} at the start"),
                Some(HaltAt::End) => format!("; halts {harts} at the end"),
                Some(HaltAt::Both) => format!("; halts {harts} at both"),
                None => String::new(),
            };
            println!(
                "{name}: counting; start {}, end {}{halting}",
                mark(start),
                mark(end)
            );
            Ok(())
        }
        CountCmd::Stop { .. } => {
            let mut b = Batch::new();
            b.write(run, 0);
            bus.run(&b)?;
            println!("{name}: stopped; the counts and the marks stay");
            Ok(())
        }
        CountCmd::Status { append, tag, .. } => {
            // A bad tag or file name is found before anything is read.
            let tags = tags_of(tag)?;
            let format = append.as_deref().map(record_format).transpose()?;
            let mut b = Batch::new();
            let running = b.read(run);
            let hits = [b.read(reg("start_hit")?), b.read(reg("end_hit")?)];
            let got = bus.run(&b)?;
            let (running, hits) = (got[running] & 1 == 1, [got[hits[0]] & 1, got[hits[1]] & 1]);
            let mut wide = |role: &str| -> Result<u64, String> { read_live_u64(bus, reg(role)?) };
            let total = wide("count")?;
            let cycles = wide("cycles")?;
            let marks = [
                (
                    "start",
                    wide("start")?,
                    hits[0],
                    wide("start_cycle")?,
                    wide("start_count")?,
                ),
                (
                    "end",
                    wide("end")?,
                    hits[1],
                    wide("end_cycle")?,
                    wide("end_count")?,
                ),
            ];
            let state = if running { "counting" } else { "stopped" };
            println!("{name}: {state}");
            println!("count     {total}");
            println!("cycles    {cycles}{}", per_cycle(total, cycles));
            for (label, value, hit, cycle, at) in marks {
                match (value, hit) {
                    (0, _) => println!("{label:<9} none"),
                    (v, 1) => println!("{label:<9} {v}: reached at cycle {cycle}, count {at}"),
                    (v, _) => println!("{label:<9} {v}: not reached"),
                }
            }
            let between = (hits == [1, 1]).then(|| {
                let (_, _, _, c0, n0) = marks[0];
                let (_, _, _, c1, n1) = marks[1];
                (c1.wrapping_sub(c0), n1.wrapping_sub(n0))
            });
            if let Some((dc, dn)) = between {
                println!("between   {dc} cycles, {dn} counted{}", per_cycle(dn, dc));
            }
            if let (Some(path), Some(format)) = (append, format) {
                let time = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let mut fields: Vec<(String, Field)> =
                    tags.into_iter().map(|(k, v)| (k, Field::Text(v))).collect();
                let num = |v: u64| Field::Num(v);
                let opt = |v: Option<u64>| v.map_or(Field::Empty, Field::Num);
                fields.push(("time".into(), num(time)));
                fields.push(("bundle".into(), Field::Text(name.to_string())));
                fields.push(("count".into(), num(total)));
                fields.push(("cycles".into(), num(cycles)));
                for (label, value, hit, cycle, at) in marks {
                    let reached = (value != 0 && hit == 1).then_some(());
                    fields.push((label.into(), opt((value != 0).then_some(value))));
                    fields.push((format!("{label}_cycle"), opt(reached.map(|()| cycle))));
                    fields.push((format!("{label}_count"), opt(reached.map(|()| at))));
                }
                fields.push(("cycles_between".into(), opt(between.map(|b| b.0))));
                fields.push(("count_between".into(), opt(between.map(|b| b.1))));
                append_record(path, format, &fields)?;
            }
            Ok(())
        }
    }
}

/// The columns `count status --append` writes after the tags.
const COUNT_COLUMNS: [&str; 12] = [
    "time",
    "bundle",
    "count",
    "cycles",
    "start",
    "start_cycle",
    "start_count",
    "end",
    "end_cycle",
    "end_count",
    "cycles_between",
    "count_between",
];

/// `--tag name=value`, checked: a name a CSV header and a JSON key can both
/// carry, used once, and not one of the columns.
fn tags_of(tags: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for tag in tags {
        let Some((name, value)) = tag.split_once('=') else {
            return Err(format!("`--tag {tag}` has no `=`: write it as NAME=VALUE."));
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "`--tag {tag}`: a name is letters, digits, `_` and `-`."
            ));
        }
        if COUNT_COLUMNS.contains(&name) {
            return Err(format!(
                "`--tag {tag}`: `{name}` is a column already. Columns: {}.",
                COUNT_COLUMNS.join(", ")
            ));
        }
        if out.iter().any(|(n, _)| n == name) {
            return Err(format!("`--tag {name}=…` is given twice."));
        }
        out.push((name.to_string(), value.to_string()));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordFormat {
    Csv,
    JsonLines,
}

fn record_format(path: &std::path::Path) -> Result<RecordFormat, String> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("csv") => Ok(RecordFormat::Csv),
        Some("jsonl") => Ok(RecordFormat::JsonLines),
        _ => Err(format!(
            "`--append {}`: give a `.csv` or a `.jsonl` file. A `.jsonl` file holds one JSON \
             object per line, so a later run can add to it.",
            path.display()
        )),
    }
}

/// One field of a record.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Field {
    Num(u64),
    Text(String),
    /// Empty in CSV, `null` in JSON.
    Empty,
}

fn csv_cell(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// The line `append_record` adds, and for CSV the header it needs.
fn record_lines(format: RecordFormat, fields: &[(String, Field)]) -> (Option<String>, String) {
    match format {
        RecordFormat::Csv => {
            let header = fields
                .iter()
                .map(|(k, _)| csv_cell(k))
                .collect::<Vec<_>>()
                .join(",");
            let row = fields
                .iter()
                .map(|(_, v)| match v {
                    Field::Num(n) => n.to_string(),
                    Field::Text(t) => csv_cell(t),
                    Field::Empty => String::new(),
                })
                .collect::<Vec<_>>()
                .join(",");
            (Some(header), row)
        }
        RecordFormat::JsonLines => {
            let body = fields
                .iter()
                .map(|(k, v)| {
                    let value = match v {
                        Field::Num(n) => n.to_string(),
                        Field::Text(t) => serde_json::Value::from(t.as_str()).to_string(),
                        Field::Empty => "null".to_string(),
                    };
                    format!("{}:{value}", serde_json::Value::from(k.as_str()))
                })
                .collect::<Vec<_>>()
                .join(",");
            (None, format!("{{{body}}}"))
        }
    }
}

/// Adds one record to `path`. A CSV file that has a header already must
/// have the same one: rows under another header would be read wrong.
fn append_record(
    path: &std::path::Path,
    format: RecordFormat,
    fields: &[(String, Field)],
) -> Result<(), String> {
    use std::io::Write;
    let (header, row) = record_lines(format, fields);
    let mut text = String::new();
    if let Some(header) = header {
        let old = match std::fs::read_to_string(path) {
            Ok(old) => old,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(read_error(path, e)),
        };
        match old.lines().next() {
            None => text.push_str(&format!("{header}\n")),
            Some(first) if first == header => {}
            Some(first) => {
                return Err(format!(
                    "{} has other columns, so the record is not added.\n  \
                     in the file: {first}\n  this record: {header}\n\
                     Give the same tags in the same order, or start another file.",
                    path.display()
                ));
            }
        }
    }
    text.push_str(&row);
    text.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("cannot add to {}: {e}", path.display()))?;
    println!("added a record to {}", path.display());
    Ok(())
}

/// `dmcontrol` that asks one hart to halt: `haltreq`, `hartsel` and
/// `dmactive`.
fn halt_dmcontrol(hart: u32) -> u32 {
    let lo = hart & 0x3ff;
    let hi = (hart >> 10) & 0x3ff;
    (1 << 31) | (lo << 16) | (hi << 6) | 1
}

/// `, 1.50 per cycle`, or nothing when no cycles were counted.
fn per_cycle(count: u64, cycles: u64) -> String {
    if cycles == 0 {
        String::new()
    } else {
        format!(", {:.2} per cycle", count as f64 / cycles as f64)
    }
}

/// Reads a 64-bit register that may be counting.
fn read_live_u64(bus: &mut Bus, offset: u32) -> Result<u64, String> {
    Ok(bus.read_split(offset, offset + 4)?)
}

fn trace(bus: &mut Bus, map: &RegisterMap, cmd: &TraceCmd) -> Result<(), String> {
    let (TraceCmd::Start { bundle, .. }
    | TraceCmd::Stop { bundle }
    | TraceCmd::Status { bundle }
    | TraceCmd::Dump { bundle, .. }) = cmd;
    let names: Vec<&str> = map.traces.iter().map(|t| t.name.as_str()).collect();
    let layout = match (bundle, names.as_slice()) {
        (_, []) => {
            return Err("this design has no trace: no bundle in Harness.toml has                  `backing = \"trace\"`."
                .to_string());
        }
        (Some(name), _) => map.traces.iter().find(|t| &t.name == name).ok_or_else(|| {
            format!(
                "`{name}` is not a trace. Traces here: {}.",
                names.join(", ")
            )
        })?,
        (None, [_]) => &map.traces[0],
        // The CPU's own, when it is the only instruction trace.
        (None, many) => {
            let mut rvfi = map
                .traces
                .iter()
                .filter(|t| t.format.as_deref() == Some("rvfi"));
            match (rvfi.next(), rvfi.next()) {
                (Some(only), None) => only,
                _ => return Err(format!("say which trace: {}.", many.join(", "))),
            }
        }
    };
    let name = layout.name.as_str();
    let reg = |role: &str| {
        role_of(map, name, role).ok_or_else(|| {
            format!("regs.json has no `{name}_{role}`. Regenerate it with this veryl-harness.")
        })
    };
    let run = reg("run")?.offset as u32;
    let pause = reg("pause")?.offset as u32;
    let arm = reg("arm")?.offset as u32;
    let after_reg = reg("after")?.offset as u32;
    let hit = reg("hit")?.offset as u32;
    let hit_at = reg("hit_at")?.offset as u32;
    let count = reg("count")?.offset as u32;
    let wrapped = reg("wrapped")?.offset as u32;
    let region = map
        .region(name)
        .ok_or_else(|| format!("regs.json has no region `{name}`. Regenerate it."))?;
    let depth = region.depth as u32;

    match cmd {
        TraceCmd::Start {
            when, now, after, ..
        } => {
            let armed = *now || !when.is_empty();
            if after.is_some() && !armed {
                return Err(
                    "`--after` counts from a trigger: give `--when` or `--now` too.".to_string(),
                );
            }
            let after = after.unwrap_or(0);
            if after >= depth {
                return Err(format!(
                    "`--after {after}` keeps more than the ring holds ({depth}), so the trigger \
                     would be overwritten. Give at most {}.",
                    depth - 1
                ));
            }
            let (mask, value) = hns_host::trace::trigger_words(layout, when)?;
            // 0 then 1: a rise starts over, also when it is recording already.
            let mut b = Batch::new();
            b.write(run, 0);
            b.write(pause, 0);
            b.write(arm, u32::from(armed));
            b.write(after_reg, after);
            if let (Some(m), Some(v)) = (role_of(map, name, "tmask"), role_of(map, name, "tvalue"))
            {
                for (i, (mw, vw)) in mask.iter().zip(&value).enumerate() {
                    b.write(m.offset as u32 + 4 * i as u32, *mw);
                    b.write(v.offset as u32 + 4 * i as u32, *vw);
                }
            }
            b.write(run, 1);
            bus.run(&b)?;
            let how = if *now {
                format!(", triggering on the first beat and keeping {after} after it")
            } else if !when.is_empty() {
                format!(", until {} and {after} after", when.join(" and "))
            } else {
                String::new()
            };
            println!("{name}: recording{how}");
            Ok(())
        }
        TraceCmd::Stop { .. } => {
            let mut b = Batch::new();
            b.write(run, 0);
            bus.run(&b)?;
            println!("{name}: stopped");
            Ok(())
        }
        TraceCmd::Status { .. } => {
            let (on, paused) = (rd(bus, run)?, rd(bus, pause)?);
            let (n, full) = (rd(bus, count)?, rd(bus, wrapped)? == 1);
            // Exactly `depth` records fill the ring without overwriting one.
            let held = match (full, n == depth) {
                (false, _) => n.to_string(),
                (true, true) => format!("{depth} (full)"),
                (true, false) => format!("{depth} (full: older ones were overwritten)"),
            };
            let trigger = if rd(bus, hit)? == 1 {
                let (at, kept) = (rd(bus, hit_at)?, rd(bus, after_reg)?);
                let since = n.wrapping_sub(at);
                Some((at, kept, since > kept, since))
            } else {
                None
            };
            let state = match (on, paused, trigger) {
                (0, _, _) => "stopped",
                (_, _, Some((_, _, true, _))) => "frozen after the trigger",
                (_, 0, _) => "recording",
                _ => "paused while the hart is halted",
            };
            println!("{name}: {state}, {n} records since the start, {held} in the ring of {depth}");
            match trigger {
                Some((at, kept, true, _)) => {
                    println!("{name}: triggered at record {at}, and kept {kept} after it")
                }
                Some((at, kept, false, since)) => println!(
                    "{name}: triggered at record {at}; {} of {kept} after it so far",
                    since - 1
                ),
                None if rd(bus, arm)? == 1 => println!("{name}: waiting for the trigger"),
                None => {}
            }
            Ok(())
        }
        TraceCmd::Dump { last, .. } => {
            // Recording is fine while nothing arrives, as on a halted hart.
            // Whether something did is told by the count, read again after.
            let (n, full) = (rd(bus, count)?, rd(bus, wrapped)? == 1);
            let mut picked = hns_host::trace::entries(n, full, depth);
            if let Some(last) = last {
                picked.drain(..picked.len().saturating_sub(*last));
            }
            // Only the words that hold the record; the window pads an entry
            // to a power of two of words.
            let words = layout.record_bits.div_ceil(32);
            let mut printer = hns_host::trace::Printer::new(layout);
            // The record number of each line, to mark the trigger.
            let trigger = (rd(bus, hit)? == 1).then_some(rd(bus, hit_at)?);
            let mut seq = n.wrapping_sub(picked.len() as u32);
            for chunk in picked.chunks((1024 / words).max(1)) {
                let mut b = hns_host::region::batch(region);
                let handles: Vec<Vec<_>> = chunk
                    .iter()
                    .map(|entry| {
                        let base = region.window_base + *entry as usize * region.entry_bytes;
                        (0..words).map(|w| b.read((base + 4 * w) as u32)).collect()
                    })
                    .collect();
                let got = bus.run(&b)?;
                for record in handles {
                    let record: Vec<u32> = record.into_iter().map(|h| got[h]).collect();
                    let mark = if trigger == Some(seq) {
                        "  <= trigger"
                    } else {
                        ""
                    };
                    println!("{}{mark}", printer.line(&record));
                    seq = seq.wrapping_add(1);
                }
            }
            if picked.is_empty() {
                println!("{name}: empty");
            } else if full && n != depth {
                println!(
                    "({} of {n} records; the older ones were overwritten)",
                    picked.len()
                );
            }
            let later = rd(bus, count)?;
            if later != n {
                eprintln!(
                    "warning: {} records arrived while the ring was read, so some lines may be \
                     newer than the ones around them. Stop it first (`hio trace stop {name}`), \
                     or halt the CPU.",
                    later.wrapping_sub(n)
                );
            }
            Ok(())
        }
    }
}

/// Reads every register in one round trip. A round trip per register is slow,
/// because a JTAG round trip is expensive.
fn dump(bus: &mut Bus, map: &RegisterMap) -> Result<(), String> {
    let width = map
        .registers
        .iter()
        .map(|r| r.name.len())
        .chain(map.regions.iter().map(|region| region.name.len()))
        .max()
        .unwrap_or(4);

    // List regions too, with how to read them. Their contents are not read
    // (too many round trips), but without the names the window shows
    // unexplained holes.
    for region in &map.regions {
        println!(
            "{:#06x}  {:<width$}  region, {} ({} x {} bytes) -- `hio read {} 0x0 {}`",
            region.window_base,
            region.name,
            size_str(region.depth * region.entry_bytes as u64),
            size_str(region.depth),
            region.entry_bytes,
            region.name,
            region.depth.min(8),
            width = width
        );
    }
    if !map.regions.is_empty() {
        println!();
    }

    let mut b = Batch::new();
    let handles: Vec<Vec<_>> = map
        .registers
        .iter()
        .map(|r| {
            (0..r.words)
                .map(|i| b.read(r.offset as u32 + 4 * i as u32))
                .collect()
        })
        .collect();
    let got = bus.run(&b)?;

    for (r, hs) in map.registers.iter().zip(handles) {
        let words: Vec<u32> = hs.into_iter().map(|h| got[h]).collect();
        println!(
            "{:#06x}  {:<width$}  {}{}",
            r.offset,
            r.name,
            show(&words),
            size_note(r, &words),
            width = width
        );
    }
    Ok(())
}

/// Adds a readable size to a size register (`(512M entries)`, `(2M)`).
///
/// The hex value stays, for pasting. Size registers are found by role, not
/// by name; by name, addresses and the magic would get an `M` too.
fn size_note(r: &hns_regs::Register, words: &[u32]) -> String {
    let value = words
        .iter()
        .rev()
        .fold(0u64, |acc, w| (acc << 32) | u64::from(*w));
    match r.role.as_deref() {
        Some("depth") => format!("  ({} entries)", size_str(value)),
        Some("dma_size" | "dma_len") => format!("  ({})", size_str(value)),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_prbs_is_named_by_its_length() {
        use super::parse_prbs;
        assert_eq!(parse_prbs("31"), Ok(5));
        assert_eq!(parse_prbs("prbs7"), Ok(1));
        assert_eq!(parse_prbs("off"), Ok(0));
        let err = parse_prbs("11").unwrap_err();
        assert!(err.contains("7, 9, 15, 23, 31 or off"), "{err}");
    }

    #[test]
    fn a_loopback_mode_round_trips_through_its_code() {
        use super::GtLoopback;
        use clap::ValueEnum;
        for mode in GtLoopback::value_variants() {
            let name = mode.to_possible_value().unwrap().get_name().to_string();
            assert_eq!(GtLoopback::of_code(mode.code()), name);
        }
    }

    use super::*;
    use clap::CommandFactory;

    /// `drain --text` ends its output on a line of its own, and leaves text
    /// that already does as it is.
    #[test]
    fn drained_text_ends_in_a_newline() {
        assert_eq!(ended(b"done".to_vec()), b"done\n");
        assert_eq!(ended(b"done\n".to_vec()), b"done\n");
        assert_eq!(ended(Vec::new()), b"");
    }

    #[test]
    fn drain_takes_text() {
        let cli = Cli::try_parse_from(["hio", "drain", "uart", "--text"]).unwrap();
        assert!(matches!(cli.cmd, Some(Cmd::Drain { text: true, .. })));
    }

    /// A value too wide for its argument is refused, not cut to its low bits:
    /// `cpu mem --write 0x1122334455667788` once wrote 0x55667788.
    #[test]
    fn a_number_too_wide_for_its_argument_is_refused() {
        assert_eq!(parse_u32("0xffffffff"), Ok(0xffff_ffff));
        assert!(parse_u32("0x1122334455667788").is_err());
        assert_eq!(parse_pair("0x0403:6014"), Ok((0x0403, 6014)));
        assert!(parse_pair("0x10000:0").is_err());
    }

    /// Wide values go out lowest word first. Reversed, a descriptor address
    /// would have its halves swapped, and with the IOMMU in identity mode the
    /// card would write to another physical address.
    #[test]
    fn a_wide_value_goes_out_low_word_first() {
        assert_eq!(
            wide_words(0x1122_3344_5566_7788, 2),
            vec![0x5566_7788, 0x1122_3344]
        );
        assert_eq!(wide_words(0x1234, 1), vec![0x1234]);
    }

    fn jtag(tdo: &[u8], tdi: &[u8]) -> hns_targets::Jtag {
        hns_targets::Jtag {
            chain_tdo_side: tdo.to_vec(),
            chain_tdi_side: tdi.to_vec(),
            ..Default::default()
        }
    }

    fn dap(tdi_side: bool, index: usize) -> hns_targets::Dap {
        hns_targets::Dap {
            tdi_side,
            index,
            mem_ap: None,
        }
    }

    /// A Zynq-7000: TDI -> DAP -> PL -> TDO. Talking to the DAP, the PL is
    /// the one TAP on its TDO side.
    #[test]
    fn the_dap_of_a_zynq_has_the_fpga_on_its_tdo_side() {
        assert_eq!(
            dap_sides(&jtag(&[], &[4]), &dap(true, 0), 6),
            Ok((vec![6], vec![]))
        );
    }

    /// Lists count from the FPGA outwards, on either side.
    #[test]
    fn the_other_taps_move_to_the_right_side_of_the_dap() {
        let j = jtag(&[8], &[5, 4, 7]);
        assert_eq!(
            dap_sides(&j, &dap(true, 1), 6),
            Ok((vec![8, 6, 5], vec![7]))
        );
        let j = jtag(&[5, 4], &[7]);
        assert_eq!(
            dap_sides(&j, &dap(false, 1), 6),
            Ok((vec![], vec![7, 6, 5]))
        );
    }

    #[test]
    fn a_dap_that_is_not_there_or_not_a_dap_is_refused() {
        assert!(dap_sides(&jtag(&[], &[4]), &dap(true, 1), 6).is_err());
        let err = dap_sides(&jtag(&[], &[5]), &dap(true, 0), 6).unwrap_err();
        assert!(err.contains("4"), "{err}");
    }

    fn span(base: u64, bytes: u64) -> Span {
        Span {
            bundle: "mem".to_string(),
            base,
            bytes,
            dut_writes: true,
        }
    }

    fn segment(paddr: u64, file: usize, memsz: u64) -> hns_host::elf::Segment {
        hns_host::elf::Segment {
            paddr,
            memsz,
            bytes: vec![0xaa; file],
        }
    }

    /// riscv-tests `-v`: `.data` with `.bss` after it in one segment. The
    /// tail is cleared, up to where the smallest memory it goes to ends.
    #[test]
    fn the_bss_after_the_data_is_cleared() {
        let mem = span(0x8000_0000, 0x10_0000);
        let seg = segment(0x8000_1000, 0x2124, 0x8010);
        assert_eq!(zero_fill(&seg, &[&mem]), 0x8010 - 0x2124);
        let small = span(0x8000_0000, 0x4000);
        assert_eq!(zero_fill(&seg, &[&mem, &small]), 0x4000 - 0x3124);
        // Nothing past the file bytes: nothing to clear.
        assert_eq!(zero_fill(&segment(0x8000_0000, 0x100, 0x100), &[&mem]), 0);
    }

    /// A segment that is all zero-fill (a Rust firmware's stack can be tens
    /// of megabytes) is left alone: its startup code clears what it needs.
    #[test]
    fn a_segment_with_no_file_bytes_is_not_cleared() {
        let mem = span(0x8000_0000, 0x200_0000);
        assert_eq!(zero_fill(&segment(0x8000_24e8, 0, 0x1ff_db18), &[&mem]), 0);
    }

    #[test]
    fn a_timeout_is_given_in_seconds() {
        assert_eq!(parse_seconds("30"), Ok(std::time::Duration::from_secs(30)));
        assert_eq!(
            parse_seconds("0.5"),
            Ok(std::time::Duration::from_millis(500))
        );
        assert!(parse_seconds("-1").is_err());
        assert!(parse_seconds("ten").is_err());
    }

    /// riscv-tests' convention: 1 passes, an odd value fails with value >> 1,
    /// and an even one is a system call this tool cannot serve.
    #[test]
    fn tohost_says_pass_or_the_failing_code() {
        assert_eq!(tohost_status(0), Ok(None));
        assert_eq!(tohost_status(1), Ok(Some(0)));
        assert_eq!(tohost_status((5 << 1) | 1), Ok(Some(5)));
        assert!(tohost_status(0x8000_1000).unwrap_err().contains("HTIF"));
    }

    /// A map without a requester is refused, and the error names the fix.
    #[test]
    fn a_design_without_a_requester_says_what_it_would_take() {
        let map = RegisterMap::from_json(
            r#"{"marker":"m","format_version":7,"generator":"g","dut":"d","word_bits":32,
                "size_bytes":8,"magic":1,"map_hash":2,"registers":[],"regions":[]}"#,
        )
        .unwrap();
        let err = require_requester(&map).unwrap_err();
        assert!(err.contains("--transport pcie"), "{err}");
        assert!(err.contains("dram"), "{err}");
    }

    /// A map of a design with a DMA engine. `requester` fills that field;
    /// `None` leaves the field out.
    fn requester_map(requester: Option<&str>) -> RegisterMap {
        let pcie = match requester {
            Some(name) => format!(
                r#","pcie":{{"vendor_id":1,"device_id":2,"bar_bytes":4096,"requester":"{name}"}}"#
            ),
            None => r#","pcie":{"vendor_id":1,"device_id":2,"bar_bytes":4096}"#.to_string(),
        };
        let region = |name: &str, base: usize| {
            format!(
                r#"{{"name":"{name}","kind":"memory","window_base":{base},"size_bytes":1024,
                    "entry_bytes":4,"depth":256}}"#
            )
        };
        RegisterMap::from_json(&format!(
            r#"{{"marker":"m","format_version":{},"generator":"g","dut":"d","word_bits":32,
                "size_bytes":4096,"magic":1,"map_hash":2,
                "registers":[{{"name":"dma_base","kind":"terminator","offset":16,"words":2,
                  "width":64,"access":"rw","role":"dma_base"}}],
                "regions":[{},{}]{pcie}}}"#,
            hns_regs::FORMAT_VERSION,
            region("mem", 1024),
            region("scratch", 2048),
        ))
        .unwrap()
    }

    /// Types `keys` into a fresh editor; the lines it finished, and the echo.
    fn typed(edit: &mut LineEdit, keys: &[u8]) -> (Vec<String>, Vec<u8>) {
        let (mut lines, mut echo) = (Vec::new(), Vec::new());
        for &k in keys {
            if let Some(line) = edit.key(k, &mut echo) {
                lines.push(line);
            }
        }
        (lines, echo)
    }

    /// The prompt's line editing: echo, Backspace, dropping a line, and
    /// going back to earlier lines with the arrows.
    #[test]
    fn the_prompt_edits_and_recalls_lines() {
        let mut edit = LineEdit::default();
        let (lines, echo) = typed(&mut edit, b"haltt\x7f\r");
        assert_eq!(lines, ["halt"]);
        assert_eq!(echo, b"haltt\x08 \x08\n");

        // Ctrl-C drops what was typed; the next line starts clean.
        let (lines, _) = typed(&mut edit, b"regs\x03step 2\r");
        assert_eq!(lines, ["step 2"]);

        // Up twice gives the line before the last one.
        let (lines, _) = typed(&mut edit, b"\x1b[A\x1b[A\r");
        assert_eq!(lines, ["halt"]);
        // Down past the newest gives an empty line again.
        let (lines, _) = typed(&mut edit, b"\x1b[A\x1b[B\r");
        assert_eq!(lines, [""]);
        assert_eq!(edit.history, ["halt", "step 2", "halt"]);
    }

    /// At `(hio)` a line is a procedure-file line; at `(hio cpu)` it is a
    /// `hio cpu` command without `cpu`. `cpu` and `up` move between them.
    #[test]
    fn the_prompt_reads_lines_by_level() {
        let top = |line| prompt_action(Level::Top, false, line);
        let cpu = |line| prompt_action(Level::Cpu, false, line);
        assert!(matches!(
            top("reset --hold"),
            Ok(PromptAction::Hio(Step::Window(Cmd::Reset {
                hold: true,
                ..
            })))
        ));
        assert!(matches!(
            top("cpu halt"),
            Ok(PromptAction::Cpu(CpuCmd::Halt { .. }))
        ));
        assert!(matches!(top("cpu"), Ok(PromptAction::Enter(Level::Cpu))));
        assert!(matches!(
            cpu("step 3"),
            Ok(PromptAction::Cpu(CpuCmd::Step { count: 3, .. }))
        ));
        // `reset` is the CPU's at `(hio cpu)`, the DUT's at `(hio)`.
        assert!(matches!(
            cpu("reset --halt"),
            Ok(PromptAction::Cpu(CpuCmd::Reset { halt: true, .. }))
        ));
        assert!(matches!(cpu("up"), Ok(PromptAction::Enter(Level::Top))));
        // The trace is the same command at both levels.
        for line in ["trace dump --last 5", "cpu trace dump --last 5"] {
            assert!(
                matches!(
                    top(line).or_else(|_| cpu(line)),
                    Ok(PromptAction::Hio(Step::Window(Cmd::Trace(
                        TraceCmd::Dump { last: Some(5), .. }
                    ))))
                ),
                "{line}"
            );
        }
        assert!(matches!(
            cpu("trace stop"),
            Ok(PromptAction::Hio(Step::Window(Cmd::Trace(
                TraceCmd::Stop { .. }
            ))))
        ));
        assert!(matches!(top("   "), Ok(PromptAction::Nothing)));
        assert!(matches!(top("help"), Ok(PromptAction::Say(_))));
        assert!(matches!(top("help read"), Ok(PromptAction::Say(_))));
        assert!(matches!(cpu("help"), Ok(PromptAction::Say(_))));
        assert!(matches!(top("exit"), Ok(PromptAction::Quit)));

        let Err(err) = cpu("read dmem 0x100") else {
            panic!("a top-level command was taken at (hio cpu)");
        };
        assert!(err.contains("`hio <line>`"), "{err}");
        let Err(err) = top("cpu boot a.elf") else {
            panic!("boot was taken at the prompt");
        };
        assert!(err.contains("on its own"), "{err}");

        // `hio` is a level's name too, and a prefix for one line.
        assert!(matches!(cpu("hio"), Ok(PromptAction::Enter(Level::Top))));
        assert!(matches!(top("hio"), Ok(PromptAction::Enter(Level::Top))));
        assert!(matches!(
            cpu("hio reset --hold"),
            Ok(PromptAction::Hio(Step::Window(Cmd::Reset {
                hold: true,
                ..
            })))
        ));
        assert!(matches!(
            top("hio read harness_magic"),
            Ok(PromptAction::Hio(Step::Window(Cmd::Read { .. })))
        ));
        assert!(matches!(
            cpu("hio cpu step 2"),
            Ok(PromptAction::Cpu(CpuCmd::Step { count: 2, .. }))
        ));

        // Inside the console, `exit` and `boot` point at its keys.
        let Err(err) = prompt_action(Level::Cpu, true, "exit") else {
            panic!("exit was taken inside the console");
        };
        assert!(err.contains("Ctrl-A x"), "{err}");
        let Err(err) = prompt_action(Level::Cpu, true, "console a.elf") else {
            panic!("console was taken inside the console");
        };
        assert!(err.contains("Ctrl-A c"), "{err}");
    }

    /// The PC is shown inside the function that holds it.
    #[test]
    fn an_address_is_named_by_the_symbol_around_it() {
        let elf = hns_host::elf::Elf {
            wide: false,
            segments: Vec::new(),
            symbols: vec![
                hns_host::elf::Symbol {
                    name: "main".to_string(),
                    value: 0x8000_0b56,
                    size: 0x40,
                    absolute: false,
                },
                hns_host::elf::Symbol {
                    name: "_start".to_string(),
                    value: 0x8000_0000,
                    size: 0,
                    absolute: false,
                },
                // A local label inside `main`, and a mangled Rust name.
                hns_host::elf::Symbol {
                    name: ".L0 ".to_string(),
                    value: 0x8000_0b5a,
                    size: 0,
                    absolute: false,
                },
                hns_host::elf::Symbol {
                    name: "_RNvMs3_Cslv7u3prg1jP_10rtt_targetNtB5_11DownChannel4read".to_string(),
                    value: 0x8000_0c00,
                    size: 0x40,
                    absolute: false,
                },
            ],
        };
        assert_eq!(symbolize(Some(&elf), 0x8000_0b5a), " <main+0x4>");
        assert_eq!(
            symbolize(Some(&elf), 0x8000_0c20),
            " <<rtt_target::DownChannel>::read+0x20>"
        );
        assert_eq!(symbolize(Some(&elf), 0x8000_0b72), " <main+0x1c>");
        assert_eq!(symbolize(Some(&elf), 0x8000_0b56), " <main>");
        assert_eq!(symbolize(Some(&elf), 0x8000_0000), " <_start>");
        assert_eq!(symbolize(Some(&elf), 0x8000_0100), "");
        assert_eq!(symbolize(None, 0x8000_0b72), "");
        // A number from the linker script is not an address.
        let mut with_abs = elf.clone();
        with_abs.symbols.push(hns_host::elf::Symbol {
            name: "_hart_stack_size".to_string(),
            value: 0x1_0000,
            size: 0,
            absolute: true,
        });
        assert_eq!(symbolize(Some(&with_abs), 0x1_0000), "");
    }

    /// A place is an address, or a symbol by its stored, readable or last
    /// name; an unclear one is refused with the names to choose from.
    #[test]
    fn a_place_is_an_address_or_a_symbol() {
        let sym = |name: &str, value| hns_host::elf::Symbol {
            name: name.to_string(),
            value,
            size: 4,
            absolute: false,
        };
        let elf = hns_host::elf::Elf {
            wide: false,
            segments: Vec::new(),
            symbols: vec![
                sym("main", 0x100),
                sym("_ZN11hazard3_bsp4getc17h0123456789abcdefE", 0x200),
                sym("_ZN11hazard3_bsp3rtt4exit17h0123456789abcdefE", 0x300),
                sym("_ZN11hazard3_bsp4exit17h0123456789abcdefE", 0x400),
            ],
        };
        let at = |place| place_address(place, Some(&elf));
        assert_eq!(at("0x80000000"), Ok(0x8000_0000));
        assert_eq!(at("main"), Ok(0x100));
        assert_eq!(at("hazard3_bsp::getc"), Ok(0x200));
        assert_eq!(at("getc"), Ok(0x200));
        assert_eq!(at("hazard3_bsp::exit"), Ok(0x400));
        let err = at("exit").unwrap_err();
        assert!(err.contains("hazard3_bsp::rtt::exit"), "{err}");
        assert!(at("nope").unwrap_err().contains("no symbol"));
        let err = place_address("main", None).unwrap_err();
        assert!(err.contains("--elf"), "{err}");
    }

    /// A map with regions `(name, kind, base)`.
    fn region_map(regions: &[(&str, &str, usize)]) -> RegisterMap {
        let regions: Vec<String> = regions
            .iter()
            .map(|(name, kind, base)| {
                format!(
                    r#"{{"name":"{name}","kind":"{kind}","window_base":{base},"size_bytes":512,
                        "entry_bytes":4,"depth":128}}"#
                )
            })
            .collect();
        RegisterMap::from_json(&format!(
            r#"{{"marker":"m","format_version":{},"generator":"g","dut":"d","word_bits":32,
                "size_bytes":4096,"magic":1,"map_hash":2,"registers":[],"regions":[{}]}}"#,
            hns_regs::FORMAT_VERSION,
            regions.join(",")
        ))
        .unwrap()
    }

    /// A map with a `host_mem` bundle `mem` and the DMA gate.
    fn steering_map() -> RegisterMap {
        let reg = |name: &str, offset: usize, words: usize, role: &str, bundle: &str| {
            let tail = if bundle.is_empty() {
                String::new()
            } else {
                format!(r#","bundle":"{bundle}""#)
            };
            format!(
                r#"{{"name":"{name}","kind":"terminator","offset":{offset},"words":{words},
                    "width":{},"access":"rw","role":"{role}"{tail}}}"#,
                32 * words
            )
        };
        let regs = [
            reg("mem_base", 0x10, 2, "host_base", "mem"),
            reg("mem_on", 0x18, 1, "host_on", "mem"),
            reg("dma_base", 0x20, 2, "dma_base", ""),
            reg("dma_size", 0x28, 1, "dma_size", ""),
            reg("dma_len", 0x2c, 1, "dma_len", ""),
        ];
        RegisterMap::from_json(&format!(
            r#"{{"marker":"m","format_version":{},"generator":"g","dut":"d","word_bits":32,
                "size_bytes":4096,"magic":1,"map_hash":2,"registers":[{}]}}"#,
            hns_regs::FORMAT_VERSION,
            regs.join(",")
        ))
        .unwrap()
    }

    /// `hostmem dma` hands the page to the DMA gate, where the design has one;
    /// any other name is a `host_mem` bundle.
    #[test]
    fn the_gate_takes_a_page_under_its_register_prefix() {
        let map = steering_map();
        assert_eq!(holder(&map, GATE), Ok(Holder::Gate));
        let err = holder(&map, "mem").unwrap_err();
        assert!(err.contains("not a `host_mem` bundle"), "{err}");
        let without_gate = region_map(&[]);
        let err = holder(&without_gate, GATE).unwrap_err();
        assert!(err.contains("`dma`"), "{err}");
    }

    /// Through `hio serve`, a client may read the registers that point the
    /// card at host memory, but not write them.
    #[test]
    fn a_served_client_does_not_steer_the_card() {
        let map = steering_map();
        let batch = |addr: u32, write: bool| {
            let mut b = Batch::new();
            b.write(0x2c, 64);
            if write {
                b.write(addr, 1);
            } else {
                b.read(addr);
            }
            b
        };
        for addr in [0x10, 0x14, 0x18] {
            let err = refuse_steering(&map, &batch(addr, true)).unwrap_err();
            assert!(err.contains("hostmem attach mem"), "{addr:#x}: {err}");
            assert!(err.contains("Nothing in this batch ran"), "{err}");
            refuse_steering(&map, &batch(addr, false)).unwrap();
        }
        for addr in [0x20, 0x24, 0x28] {
            let err = refuse_steering(&map, &batch(addr, true)).unwrap_err();
            assert!(err.contains("`dma_"), "{addr:#x}: {err}");
        }
        // The descriptor stays the client's: the gate keeps it in the window.
        refuse_steering(&map, &batch(0x2c, true)).unwrap();
    }

    /// `hio cpu` finds the Debug Module by the region kind, not by its name,
    /// and asks when there is more than one.
    #[test]
    fn the_debug_module_is_the_region_of_kind_dmi() {
        let one = region_map(&[("ram", "memory", 0), ("dbg", "dmi", 1024)]);
        assert_eq!(dmi_base(&one, None).unwrap(), 1024);

        let none = region_map(&[("ram", "memory", 0)]);
        let err = dmi_base(&none, None).unwrap_err();
        assert!(err.contains("backing = \"dmi\""), "{err}");

        let two = region_map(&[("dm0", "dmi", 0), ("dm1", "dmi", 512)]);
        let err = dmi_base(&two, None).unwrap_err();
        assert!(err.contains("--dmi") && err.contains("dm0, dm1"), "{err}");
        assert_eq!(dmi_base(&two, Some("dm1")).unwrap(), 512);
        let err = dmi_base(&two, Some("dm2")).unwrap_err();
        assert!(err.contains("dm0, dm1"), "{err}");
    }

    /// A procedure file may halt and read registers, but not take over the
    /// terminal.
    #[test]
    fn a_procedure_file_takes_the_debug_commands_but_not_boot() {
        assert!(matches!(
            parse_step("cpu halt --hart 1"),
            Ok(Step::Window(Cmd::Cpu(CpuCmd::Halt { .. })))
        ));
        assert!(matches!(
            parse_step("cpu regs pc 0x80000000"),
            Ok(Step::Window(Cmd::Cpu(CpuCmd::Regs { .. })))
        ));
        let Err(err) = parse_step("cpu boot a.elf") else {
            panic!("boot was taken in a procedure file");
        };
        assert!(err.contains("run them on their own"), "{err}");
        let Err(err) = parse_step("cpu wait --timeout 5") else {
            panic!("wait was taken in a procedure file");
        };
        assert!(err.contains("run them on their own"), "{err}");
    }

    /// The DMA engine is used only on the memory it is wired to.
    ///
    /// Used for another bundle, it would move the wrong memory: a write
    /// silently damages it, and a read may "match" data left by an earlier
    /// run with the same seed.
    #[test]
    fn the_requester_is_only_used_on_the_memory_it_reaches() {
        let map = requester_map(Some("mem"));
        let mem = mem_port(&map, "mem").unwrap();
        let scratch = mem_port(&map, "scratch").unwrap();
        let big = 1 << 20;

        // Large goes to the card, small to the window.
        assert_eq!(
            route(&map, "pcie", "memtest", "mem", &mem, big, DMA_ABOVE, None).unwrap(),
            Route::Card { forced: false }
        );
        assert_eq!(
            route(&map, "pcie", "memtest", "mem", &mem, 1024, DMA_ABOVE, None).unwrap(),
            Route::Window { note: None }
        );
        // `--dma` and `--pio` ignore the size.
        assert_eq!(
            route(
                &map,
                "pcie",
                "memtest",
                "mem",
                &mem,
                4,
                DMA_ABOVE,
                Some(true)
            )
            .unwrap(),
            Route::Card { forced: true }
        );
        assert_eq!(
            route(
                &map,
                "pcie",
                "memtest",
                "mem",
                &mem,
                big,
                DMA_ABOVE,
                Some(false)
            )
            .unwrap(),
            Route::Window { note: None }
        );

        // Another bundle quietly uses the window, however large. The design
        // decides this, so a message would never change.
        assert_eq!(
            route(
                &map, "pcie", "memtest", "scratch", &scratch, big, DMA_ABOVE, None
            )
            .unwrap(),
            Route::Window { note: None }
        );
        // Forced, it refuses and names the memory it is wired to.
        let err = route(
            &map,
            "pcie",
            "memtest",
            "scratch",
            &scratch,
            big,
            DMA_ABOVE,
            Some(true),
        )
        .unwrap_err();
        assert!(err.contains("`mem`, not `scratch`"), "{err}");
        assert!(err.contains("Drop --dma"), "{err}");
    }

    /// A map that does not name the requester's memory does not use the card.
    /// A wrong guess would damage another memory.
    ///
    /// The fallback says why, because a fast command becomes slow. It also
    /// gives the fix: regenerate the map; no new bitstream is needed.
    #[test]
    fn a_map_that_does_not_name_the_requester_memory_falls_back_and_says_why() {
        let map = requester_map(None);
        let mem = mem_port(&map, "mem").unwrap();
        let Route::Window { note: Some(note) } = route(
            &map,
            "pcie",
            "memtest",
            "mem",
            &mem,
            1 << 20,
            DMA_ABOVE,
            None,
        )
        .unwrap() else {
            panic!("expected the window with a note");
        };
        assert!(note.contains("veryl harness gen"), "{note}");
        assert!(note.contains("still matches"), "{note}");

        let err = route(
            &map,
            "pcie",
            "memtest",
            "mem",
            &mem,
            1 << 20,
            DMA_ABOVE,
            Some(true),
        )
        .unwrap_err();
        assert!(err.contains("veryl harness gen"), "{err}");
    }

    /// The card moves data over PCIe. In a JTAG run it would test PCIe while
    /// the user thinks they test JTAG.
    #[test]
    fn the_card_does_not_move_data_for_a_jtag_run() {
        let map = requester_map(Some("mem"));
        let mem = mem_port(&map, "mem").unwrap();
        assert_eq!(
            route(
                &map,
                "jtag",
                "memtest",
                "mem",
                &mem,
                1 << 30,
                DMA_ABOVE,
                None
            )
            .unwrap(),
            Route::Window { note: None }
        );
        assert!(
            route(
                &map,
                "jtag",
                "memtest",
                "mem",
                &mem,
                4,
                DMA_ABOVE,
                Some(true)
            )
            .is_err()
        );
    }

    /// The card writes the same bytes as the window.
    ///
    /// The window pads the last entry with 0 (`entry_words`). If the DMA
    /// engine stopped at a partial length, old data would remain there, and
    /// the result would depend on the route.
    #[test]
    fn a_piece_is_cut_into_descriptors_and_padded_like_the_window() {
        let map = requester_map(Some("mem"));
        let port = mem_port(&map, "mem").unwrap();
        // 10 bytes = 3 entries (the last holds only 2 bytes).
        let piece = Piece {
            entry: 5,
            addr: None,
            bytes: (1..=10).collect(),
        };
        assert_eq!(piece_span(&port, &piece), 12);
        // With 8 bytes per descriptor: 8 + 4. Never split inside an entry.
        assert_eq!(piece_chunks(&port, &piece, 8), vec![(0, 8), (8, 4)]);
        assert_eq!(piece_chunks(&port, &piece, 4096), vec![(0, 12)]);

        let mut out = [0xffu8; 4];
        piece_bytes(&piece, 8, 4, &mut out);
        assert_eq!(out, [9, 10, 0, 0]);

        // The same words as a window write.
        let mut all = [0u8; 12];
        piece_bytes(&piece, 0, 12, &mut all);
        let window: Vec<u32> = piece
            .bytes
            .chunks(4)
            .flat_map(|chunk| entry_words(chunk, 1))
            .collect();
        let card: Vec<u32> = all
            .chunks(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert_eq!(window, card);
    }

    /// Only the counters that grew are reported, each by name. They saturate
    /// and never return to 0, so only differences count.
    #[test]
    fn only_what_grew_during_the_run_is_reported() {
        let before = Losses {
            rq_drops: 3,
            rc_cor: 7,
            rc_uncor: 0,
        };
        assert!(before.since(&before).is_empty());

        let now = Losses {
            rq_drops: 5,
            rc_cor: 7,
            rc_uncor: 1,
        };
        let lines = now.since(&before);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("dma_rq_drops +2"), "{lines:?}");
        assert!(lines[1].contains("dma_rc_uncor +1"), "{lines:?}");
    }

    /// Sizes print the way `--size` takes them, so `check` output can be pasted.
    #[test]
    fn a_size_is_printed_the_way_it_is_typed() {
        assert_eq!(size_str(64 << 20), "64M");
        assert_eq!(size_str(2 << 20), "2M");
        assert_eq!(size_str(4096), "4k");
        assert_eq!(size_str(2 << 30), "2G");
        assert_eq!(size_str(1000), "1000");
        // Parsing the output gives the same value.
        for bytes in [64u64 << 20, 4096, 2 << 30] {
            assert_eq!(parse_u64(&size_str(bytes)).unwrap(), bytes);
        }
    }

    /// Only size registers get a readable size. An `M` on an address or the
    /// magic would mislead.
    #[test]
    fn only_size_registers_get_a_readable_size() {
        let map = RegisterMap::from_json(&format!(
            r#"{{"marker":"m","format_version":{},"generator":"g","dut":"d","word_bits":32,
                "size_bytes":64,"magic":1,"map_hash":2,
                "registers":[
                  {{"name":"mem_depth","kind":"terminator","offset":0,"words":1,"width":32,
                    "access":"ro","bundle":"mem","role":"depth"}},
                  {{"name":"dma_size","kind":"terminator","offset":4,"words":1,"width":32,
                    "access":"rw","role":"dma_size"}},
                  {{"name":"dma_base","kind":"terminator","offset":8,"words":2,"width":64,
                    "access":"rw","role":"dma_base"}}]}}"#,
            hns_regs::FORMAT_VERSION
        ))
        .unwrap();
        let by = |name: &str| map.get(name).unwrap();
        assert_eq!(
            size_note(by("mem_depth"), &[0x2000_0000]),
            "  (512M entries)"
        );
        assert_eq!(size_note(by("dma_size"), &[0x0020_0000]), "  (2M)");
        assert_eq!(size_note(by("dma_base"), &[0x0020_0000, 0]), "");
    }

    /// A script refuses `check`. It looks at things before the window opens,
    /// and in a script the window is already open.
    #[test]
    fn a_script_refuses_check() {
        let Err(err) = parse_step("check") else {
            panic!("check was accepted in a script");
        };
        assert!(err.contains("on its own"), "{err}");
    }

    /// A script can use `reset`, so "hold, load, release" fits in one script.
    #[test]
    fn a_script_holds_and_releases_the_dut() {
        for line in ["reset", "reset --hold", "reset --release"] {
            assert!(
                matches!(parse_step(line), Ok(Step::Window(Cmd::Reset { .. }))),
                "{line}"
            );
        }
        assert!(parse_step("reset --hold --release").is_err());
    }

    /// `hostmem` holds its page across lines, so it belongs in a script.
    #[test]
    fn a_script_hands_host_memory_to_the_dut() {
        for line in [
            "hostmem attach hmem",
            "hostmem load hmem pattern.bin --at 0x2000",
            "hostmem read hmem 64 8",
            "hostmem write hmem 0x40 1 0xdead_beef",
            "hostmem save hmem out.bin --at 0 --len 4096",
            "hostmem detach hmem",
        ] {
            assert!(
                matches!(parse_step(line), Ok(Step::Window(Cmd::Hostmem(_)))),
                "{line}"
            );
        }
    }

    /// The host side stops at the aperture too, so `load` cannot fill bytes
    /// the DUT will never be allowed to reach.
    #[test]
    fn host_memory_is_reached_only_inside_the_aperture() {
        assert_eq!(host_span("hmem", 0x1000, 0xff0, 16), Ok(0xff0..0x1000));
        let err = host_span("hmem", 0x1000, 0xff0, 17).unwrap_err();
        assert!(err.contains("do not fit in `hmem`"), "{err}");
        assert!(host_span("hmem", 0x1000, u64::MAX, 2).is_err());
    }

    /// The same code means different things per direction. On the read side
    /// 10 is a completion UR (the IOMMU refused); on the write side it is an
    /// AXI write SLVERR. Mixing them up blames the memory for a host setting.
    #[test]
    fn an_engine_error_is_named_by_the_table_of_its_direction() {
        assert!(engine_error(true, 10).contains("UR"));
        assert_eq!(engine_error(false, 10), "AXI write SLVERR");
        assert_eq!(engine_error(false, 15), "timeout");
        assert_eq!(engine_error(true, 1), "timeout");
    }

    /// A wrong value is traced to an address one bit away.
    ///
    /// A dead address line maps to an address a power of two away, not to
    /// a neighbour. This tells wiring from storage faults without a full
    /// search.
    #[test]
    fn a_value_from_one_address_bit_away_is_named() {
        let seed = 1;
        let depth = 1 << 20;
        let words = 1;

        // Bit 12 is stuck: reading 0x1234 returns the contents of 0x0234.
        let e = 0x1234;
        let other = e ^ (1 << 12);
        let got = pattern(seed, other, 0);
        let (oe, ow, bit) = alias_of(seed, e, 0, got, depth, words).unwrap();
        assert_eq!((oe, ow), (other, 0));
        assert_eq!(bit, 12);

        // A value from nowhere gets no guess.
        assert!(alias_of(seed, e, 0, 0xdead_beef, depth, words).is_none());
    }

    /// Without a file, `program` takes the bitstream next to the map.
    #[test]
    fn the_bitstream_beside_the_map_is_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let map = dir.path().join("regs.json");
        std::fs::write(&map, "{}").unwrap();
        let out = dir.path().join("syn").join("output");
        std::fs::create_dir_all(&out).unwrap();

        // Nothing yet: say where it looked and how to build one.
        let err = bitstream_beside(map.to_str().unwrap()).unwrap_err();
        assert!(err.contains("syn/output"), "{err}");
        assert!(err.contains("make"), "{err}");

        // One file: use it.
        std::fs::write(out.join("dut_hns_top.bit"), b"x").unwrap();
        assert_eq!(
            bitstream_beside(map.to_str().unwrap()).unwrap(),
            out.join("dut_hns_top.bit")
        );

        // Two files: do not choose.
        std::fs::write(out.join("other.bit"), b"x").unwrap();
        let err = bitstream_beside(map.to_str().unwrap()).unwrap_err();
        assert!(err.contains("dut_hns_top.bit"), "{err}");
        assert!(err.contains("other.bit"), "{err}");

        // A .svf beside the .bit is the same design: the .bit is taken.
        std::fs::remove_file(out.join("other.bit")).unwrap();
        std::fs::write(out.join("dut_hns_top.svf"), b"x").unwrap();
        assert_eq!(
            bitstream_beside(map.to_str().unwrap()).unwrap(),
            out.join("dut_hns_top.bit")
        );

        // A .svf alone is taken.
        std::fs::remove_file(out.join("dut_hns_top.bit")).unwrap();
        assert_eq!(
            bitstream_beside(map.to_str().unwrap()).unwrap(),
            out.join("dut_hns_top.svf")
        );
        std::fs::remove_file(out.join("dut_hns_top.svf")).unwrap();
        std::fs::write(out.join("dut_hns_top.bit"), b"x").unwrap();

        // Files that are neither .bit nor .svf do not count.
        std::fs::write(out.join("dut_hns_top.dcp"), b"x").unwrap();
        std::fs::write(out.join("timing.rpt"), b"x").unwrap();
        assert_eq!(
            bitstream_beside(map.to_str().unwrap()).unwrap(),
            out.join("dut_hns_top.bit")
        );
    }

    /// `--size 256M` means the same number as `256M` in `Harness.toml`. An
    /// error that suggests `--size 256M` must accept it.
    #[test]
    fn sizes_are_spelled_the_same_way_everywhere() {
        assert_eq!(parse_u64("256M").unwrap(), 256 * 1024 * 1024);
        assert_eq!(parse_u64("4k").unwrap(), 4096);
        assert_eq!(parse_u64("64K").unwrap(), 65536);
        assert_eq!(parse_u64("2g").unwrap(), 2 * 1024 * 1024 * 1024);
        // Plain numbers and hex are unchanged.
        assert_eq!(parse_u64("1024").unwrap(), 1024);
        assert_eq!(parse_u64("0x100").unwrap(), 256);
        assert_eq!(parse_u64("1_048_576").unwrap(), 1024 * 1024);
        // A wrong unit gets the right spelling in the error.
        let err = parse_u64("256MB").unwrap_err();
        assert!(err.contains("256M"), "{err}");

        // Word counts take the same spelling (`hio read mem 0 16k`).
        assert_eq!(parse_usize("16k").unwrap(), 16384);
    }

    /// A rate counts in thousands: `--tck-hz 15M` is 15,000,000, not
    /// 15,728,640. It has its own parser, so each caller picks the rule.
    #[test]
    fn a_rate_counts_in_thousands_not_in_kibi() {
        assert_eq!(parse_rate_u32("15M").unwrap(), 15_000_000);
        assert_eq!(parse_rate_u32("48m").unwrap(), 48_000_000);
        assert_eq!(parse_rate_u32("100k").unwrap(), 100_000);
        assert_eq!(parse_rate_u32("15000000").unwrap(), 15_000_000);
        // The same spelling as a size counts in powers of two.
        assert_eq!(parse_u64("15M").unwrap(), 15 * 1024 * 1024);
    }

    /// An offset past the window is refused before it is sent.
    ///
    /// The bridge carries only the window's address bits, so a larger offset
    /// wraps. On the board, `hio read 0x1018` returned the magic at `0x18`
    /// with exit code 0. The RTL cannot detect this, so it is stopped here.
    #[test]
    fn an_offset_past_the_window_is_refused_instead_of_wrapping() {
        let map = RegisterMap::from_json(&sample_map()).unwrap();

        // Inside the window, it passes.
        assert_eq!(offset_of(&map, "0x8").unwrap(), 8);
        assert_eq!(offset_of(&map, "0xc").unwrap(), 12);

        // Just past the end, and offsets that would wrap into the window.
        for past in ["0x10", "0x18", "0x1018"] {
            let err = offset_of(&map, past).expect_err(past);
            assert!(err.contains("past the end of the window"), "{err}");
            // The error names the window's last word.
            assert!(err.contains("0xc"), "{err}");
        }

        // An unaligned offset does not silently become the word below.
        let err = offset_of(&map, "0x6").unwrap_err();
        assert!(err.contains("word boundary"), "{err}");
        assert!(err.contains("0x4"), "{err}");
    }

    /// A 16-byte window. The version comes from the constant, so a format bump
    /// does not break the test.
    fn sample_map() -> String {
        format!(
            r#"{{
            "marker": "veryl-harness:generated",
            "format_version": {},
            "generator": "veryl-harness",
            "dut": "dut_top",
            "target": "digilent/arty-a7-35",
            "word_bits": 32,
            "size_bytes": 16,
            "magic": 1447580238,
            "map_hash": 305419896,
            "registers": [
                {{"name": "i_data", "kind": "port", "offset": 8, "words": 1,
                 "width": 8, "access": "rw", "bundle": "csr", "value": null,
                 "role": null, "self_clearing": null}}
            ]
        }}"#,
            hns_regs::FORMAT_VERSION
        )
    }

    /// JTAG-only commands are refused over PCIe instead of silently using JTAG.
    #[test]
    fn the_jtag_only_commands_are_refused_over_pcie() {
        for args in [
            vec!["hio", "--transport", "pcie", "probe"],
            vec!["hio", "--transport", "pcie", "erase"],
            vec!["hio", "--transport", "pcie", "program", "x.bit"],
        ] {
            let cli = Cli::parse_from(args.clone());
            let err = run_cli(cli).unwrap_err();
            assert!(
                err.contains("cannot run over PCIe"),
                "{args:?} should be refused, got: {err}"
            );
            // The error gives the fix.
            assert!(err.contains("without `--transport pcie`"), "{err}");
        }
    }

    /// `--pio` and `--dma` cannot both be given. Picking one of them would
    /// ignore the other.
    #[test]
    fn the_two_paths_cannot_both_be_forced() {
        let text = match Cli::try_parse_from(["hio", "memtest", "mem", "--pio", "--dma"]) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("both paths were accepted at once"),
        };
        assert!(text.contains("--pio") && text.contains("--dma"), "{text}");

        // Each alone is accepted.
        assert!(Cli::try_parse_from(["hio", "memtest", "mem", "--pio"]).is_ok());
        assert!(Cli::try_parse_from(["hio", "memtest", "mem", "--dma"]).is_ok());
    }

    /// `--mps` takes only TLP payload sizes. No value means no limit (0).
    #[test]
    fn a_payload_size_that_is_not_a_step_is_refused() {
        assert_eq!(mps_limit(None).unwrap(), 0);
        assert_eq!(mps_limit(Some(128)).unwrap(), 1);
        assert_eq!(mps_limit(Some(512)).unwrap(), 3);
        assert_eq!(mps_limit(Some(4096)).unwrap(), 6);

        let err = mps_limit(Some(300)).unwrap_err();
        // The error lists the valid sizes.
        assert!(err.contains("128, 256, 512, 1024, 2048, 4096"), "{err}");
    }

    /// In a JTAG run, `--dma` is refused before the board is touched. The
    /// card moves data over PCIe, so it would test PCIe instead of JTAG.
    #[test]
    fn the_card_does_not_carry_the_data_for_a_jtag_run() {
        let err = run_cli(Cli::parse_from(["hio", "memtest", "mem", "--dma"])).unwrap_err();
        assert!(err.contains("over PCIe"), "{err}");
        // The error gives the fix.
        assert!(err.contains("-p memtest"), "{err}");

        // The same for `load`.
        let err = run_cli(Cli::parse_from(["hio", "load", "mem", "a.bin", "--dma"])).unwrap_err();
        assert!(err.contains("-p load"), "{err}");

        // A server over PCIe moves data with the card, so `--connect` is
        // not refused here. It stops later, at the missing map.
        let err = run_cli(Cli::parse_from([
            "hio",
            "--connect",
            "127.0.0.1:1",
            "memtest",
            "mem",
            "--dma",
        ]))
        .unwrap_err();
        assert!(!err.contains("over PCIe"), "{err}");
    }

    /// The `memtest` thread default (4 over PCIe) is an `Option`, so it does
    /// not trigger the JTAG refusal. Only an explicit `--threads` does.
    #[test]
    fn the_memtest_default_does_not_refuse_over_jtag() {
        // Without the flag, JTAG passes (and stops later at the missing map).
        let err = run_cli(Cli::parse_from(["hio", "memtest", "mem"])).unwrap_err();
        assert!(!err.contains("only does anything over PCIe"), "{err}");

        // Refused only when given explicitly.
        let err =
            run_cli(Cli::parse_from(["hio", "memtest", "mem", "--threads", "4"])).unwrap_err();
        assert!(err.contains("only does anything over PCIe"), "{err}");
    }

    /// `--threads` works only over PCIe, so it is refused before the board is
    /// touched.
    #[test]
    fn threads_without_pcie_is_refused() {
        let err = run_cli(Cli::parse_from(["hio", "bench", "mem", "--threads", "8"])).unwrap_err();
        assert!(err.contains("only does anything over PCIe"), "{err}");
        // The error gives the fix.
        assert!(err.contains("-p"), "{err}");
        // And why it does not help over JTAG.
        assert!(err.contains("batching"), "{err}");

        // One thread is the default, so it passes (and stops at the missing map).
        let err = run_cli(Cli::parse_from(["hio", "bench", "mem", "--threads", "1"])).unwrap_err();
        assert!(!err.contains("only does anything over PCIe"), "{err}");
    }

    /// The suite picks what to measure itself, so the options that name a
    /// region or a range do not go with it.
    #[test]
    fn the_suite_takes_no_region() {
        for args in [
            vec!["hio", "bench", "--suite", "mem"],
            vec!["hio", "bench", "--suite", "--both"],
            vec!["hio", "bench", "--suite", "--threads", "4"],
            vec!["hio", "bench", "--json", "perf.jsonl"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
        let cli = Cli::parse_from(["hio", "bench", "--suite", "--json", "perf.jsonl"]);
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Bench {
                suite: true,
                json: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn a_suite_rate_keeps_its_digits() {
        assert_eq!(mb_per_s(40_000, 0.1), "0.400");
        assert_eq!(mb_per_s(8_500_000, 1.0), "8.50");
        assert_eq!(mb_per_s(1_521_700_000, 1.0), "1521.7");
    }

    /// Each DMA descriptor of the suite carries a pattern that does not
    /// repeat, so data from another descriptor or another size shows.
    #[test]
    fn the_suite_pattern_does_not_repeat() {
        let a = suite_pattern(4096, 1);
        assert_eq!(a.len(), 4096);
        assert_eq!(a, suite_pattern(4096, 1));
        assert_ne!(a, suite_pattern(4096, 2));
        let words: std::collections::HashSet<&[u8]> = a.chunks(8).collect();
        assert_eq!(words.len(), 512);
        // Not a multiple of 8.
        assert_eq!(suite_pattern(13, 1).len(), 13);
    }

    /// A record leaves out what was not measured instead of writing null.
    #[test]
    fn a_suite_record_leaves_out_what_does_not_apply() {
        let m = Measured::new("w", 2, 8, std::time::Duration::from_millis(1));
        let json = serde_json::to_string(&m).unwrap();
        assert!(!json.contains("card_secs"), "{json}");
        assert!(json.contains(r#""count":2"#), "{json}");
    }

    /// `-p` means `--transport pcie`.
    #[test]
    fn the_short_flag_selects_pcie() {
        let short = Cli::parse_from(["hio", "-p", "id"]);
        let long = Cli::parse_from(["hio", "--transport", "pcie", "id"]);
        let named = Cli::parse_from(["hio", "-t", "pcie", "id"]);
        assert_eq!(short.transport_name(), "pcie");
        assert_eq!(long.transport_name(), "pcie");
        assert_eq!(named.transport_name(), "pcie");
        // The default stays jtag.
        assert_eq!(Cli::parse_from(["hio", "id"]).transport_name(), "jtag");
        // Both at once are refused, so there is no "which one wins" rule.
        assert!(Cli::try_parse_from(["hio", "-p", "--transport", "jtag", "id"]).is_err());
    }

    /// An unknown transport does not silently become jtag.
    #[test]
    fn an_unknown_transport_is_refused() {
        let map: RegisterMap = RegisterMap::from_json(&sample_map()).unwrap();
        let cli = Cli::parse_from(["hio", "--transport", "nonsense", "id"]);
        let err = match open_bus(&cli, "regs.json", &map) {
            Err(err) => err,
            Ok(_) => panic!("an unknown transport must not open anything"),
        };
        assert!(err.contains("not a transport"), "{err}");
        assert!(err.contains("jtag"), "{err}");
    }

    /// `--connect` reaches a server, checks what it serves, and refuses what
    /// only the server's machine can do.
    #[test]
    fn connect_reaches_a_server_that_serves_this_map() {
        let map: RegisterMap = RegisterMap::from_json(&sample_map()).unwrap();
        let start = |info: hns_host::hns2::Info| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            std::thread::spawn(move || {
                let mut window = hns_host::hns2::Batches {
                    info,
                    run: |_: &Batch| Err("no window".to_string()),
                };
                hns_host::hns2::serve(listener, &mut window, |_| {})
            });
            addr
        };
        let info = hns_host::hns2::Info {
            server: "test".to_string(),
            kind: "board".to_string(),
            target: map.target.clone(),
            master: "pcie".to_string(),
            map_hash: Some(map.map_hash),
            max_ops: 16,
            program_files: Vec::new(),
        };
        let addr = start(info.clone());
        let cli = Cli::parse_from(["hio", "--connect", &addr, "id"]);
        match open_bus(&cli, "no-such-dir/regs.json", &map) {
            Ok(bus) => assert_eq!(bus.master(), "pcie"),
            Err(e) => panic!("{e}"),
        }
        // Another map, or a simulation, is named before anything runs.
        let other = start(hns_host::hns2::Info {
            map_hash: Some(map.map_hash ^ 1),
            ..info.clone()
        });
        let cli = Cli::parse_from(["hio", "--connect", &other, "id"]);
        let err = open_bus(&cli, "regs.json", &map).err().unwrap();
        assert!(err.contains("map hash"), "{err}");
        let sim = start(hns_host::hns2::Info {
            kind: "sim".to_string(),
            ..info
        });
        let cli = Cli::parse_from(["hio", "--connect", &sim, "id"]);
        let err = open_bus(&cli, "regs.json", &map).err().unwrap();
        assert!(err.contains("a simulation"), "{err}");
    }

    #[test]
    fn a_server_names_only_files_beside_the_bitstream() {
        assert!(plain_file_name("ps7_init.tcl"));
        for name in ["", ".", "..", ".hidden", "../x", "a/b", "/etc/passwd"] {
            assert!(!plain_file_name(name), "{name:?}");
        }
    }

    #[test]
    fn connect_refuses_the_cable_and_dma() {
        for args in [
            vec!["hio", "--connect", "h:1", "program", "x.svf"],
            vec![
                "hio",
                "--connect",
                "h:1",
                "program",
                "--allow-any-device",
                "x.bit",
            ],
            vec!["hio", "--connect", "h:1", "probe"],
            vec!["hio", "--connect", "h:1", "dma-fire", "mem"],
            vec!["hio", "--connect", "h:1", "serve"],
        ] {
            let err = run_cli(Cli::parse_from(&args)).unwrap_err();
            assert!(err.contains("--connect"), "{args:?}: {err}");
        }
        // A transport and a server at once: which one would win?
        assert!(Cli::try_parse_from(["hio", "-p", "--connect", "h:1", "id"]).is_err());
    }

    /// clap's own consistency check. Conflicts in the argument definitions
    /// (name clashes, a `conflicts_with` naming nothing) panic at run time.
    #[test]
    fn the_command_line_definition_is_consistent() {
        Cli::command().debug_assert();
        short_help_command().debug_assert();
    }

    #[test]
    fn the_short_help_leaves_the_rare_parts_to_list_and_help_options() {
        let short = short_help_command()
            .color(clap::ColorChoice::Never)
            .render_help()
            .to_string();
        assert!(short.contains("  read "), "{short}");
        assert!(short.contains("See all commands with --list"), "{short}");
        assert!(short.contains("--serial"), "{short}");
        for rare in ["dma-fire", "--vid", "--layout-init", "--bdf"] {
            assert!(
                !short.contains(rare),
                "{rare} is in the short help:\n{short}"
            );
        }
        // --help prints the same short help, not the long one.
        let err = short_help_command()
            .color(clap::ColorChoice::Never)
            .try_get_matches_from(["hio", "--help"])
            .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
        assert_eq!(err.to_string(), short);
        let help = short_help_command()
            .color(clap::ColorChoice::Never)
            .render_help()
            .to_string();
        assert_eq!(help, short, "`hio help` prints the same as `hio --help`");

        // Below `hio`, -h is short and --help is long, as clap has it.
        let help_of = |args: &[&str]| {
            let err = short_help_command()
                .color(clap::ColorChoice::Never)
                .try_get_matches_from(args)
                .unwrap_err();
            assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp, "{args:?}");
            err.to_string()
        };
        let long = help_of(&["hio", "cpu", "boot", "--help"]);
        assert!(long.contains("Made to be a cargo runner"), "{long}");
        let brief = help_of(&["hio", "cpu", "boot", "-h"]);
        assert!(!brief.contains("Made to be a cargo runner"), "{brief}");
        assert!(brief.contains("--wait-ms"), "{brief}");
        assert!(help_of(&["hio", "cpu", "--help"]).contains("  console "));
        assert!(help_of(&["hio", "read", "--help"]).contains("<WHO>"));

        assert!(command_list().contains("  dma-fire "));
        let options = options_help();
        assert!(options.contains("--layout-init <DATA:DIR>"), "{options}");
        assert!(options.contains("Digilent Adept USB Device"), "{options}");
    }

    fn map_json(version: u32) -> String {
        format!(
            r#"{{"marker":"veryl-harness:generated","format_version":{version},
               "generator":"veryl-harness","dut":"d","target":"digilent/arty-a7-35",
               "word_bits":32,"size_bytes":16,"magic":1447580238,"map_hash":1,
               "registers":[]}}"#
        )
    }

    fn write_temp(name: &str, text: &str) -> String {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// `gen --out-dir hns/<board>` puts the map one level down. One such map
    /// is found; with two, hio asks rather than pick another board's.
    #[test]
    fn the_only_map_under_hns_is_found_and_two_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let place = |sub: &str| {
            std::fs::create_dir_all(root.join(sub)).unwrap();
            std::fs::write(root.join(sub).join("regs.json"), "{}").unwrap();
        };
        let fixed = ["regs.json", "hns/regs.json"];

        assert_eq!(regs_candidates_in(root).unwrap(), fixed);
        place("hns/vcu118");
        assert_eq!(
            regs_candidates_in(root).unwrap(),
            ["regs.json", "hns/regs.json", "hns/vcu118/regs.json"]
        );
        place("hns/sim");
        let two = regs_candidates_in(root).unwrap_err();
        assert!(two.contains("hns/sim/regs.json"), "{two}");
        assert!(two.contains("hns/vcu118/regs.json"), "{two}");
        assert!(two.contains("--regs"), "{two}");
        // A map in a fixed place wins, as before.
        place("hns");
        assert_eq!(regs_candidates_in(root).unwrap(), fixed);
    }

    /// "Missing" and "unreadable" are different. Mixed up, a stale
    /// `regs.json` reads as "no map found", and someone who passed `--regs`
    /// is told to pass `--regs`.
    #[test]
    fn a_map_that_cannot_be_read_says_why_instead_of_looking_absent() {
        let missing = std::env::temp_dir().join("hio-no-such-regs.json");
        let _ = std::fs::remove_file(&missing);
        let missing = missing.to_string_lossy().into_owned();
        assert!(read_map(&[missing]).unwrap().is_none());

        let stale = write_temp(
            "hio-stale-regs.json",
            &map_json(hns_regs::FORMAT_VERSION - 1),
        );
        let err = read_map(std::slice::from_ref(&stale)).unwrap_err();
        assert!(err.contains("format_version"), "{err}");
        assert!(err.contains(&stale), "the path is named: {err}");
        assert!(err.contains("veryl harness gen"), "the fix is named: {err}");

        let good = write_temp("hio-good-regs.json", &map_json(hns_regs::FORMAT_VERSION));
        let (_, map) = read_map(&[good]).unwrap().unwrap();
        // This is what lets `--target` be left out.
        assert_eq!(map.target.as_deref(), Some("digilent/arty-a7-35"));
    }

    /// A map generated from a target file stops until the file is passed.
    ///
    /// Older generators wrote the path into `target`. The error must give the
    /// fix (`--target-file`) and name `regs.json`. A map made from a name
    /// still resolves.
    #[test]
    fn a_map_from_a_target_file_asks_for_the_file() {
        let with = |name: &str, target: &str| {
            let text = map_json(hns_regs::FORMAT_VERSION)
                .replace(r#""target":"digilent/arty-a7-35","#, target);
            write_temp(name, &text)
        };
        let run = |path: &str| resolve_target(&Cli::parse_from(["hio", "--regs", path, "id"]));

        let file = with("hio-file-regs.json", r#""target_source":"file","#);
        let err = run(&file).unwrap_err();
        assert!(err.contains("--target-file"), "{err}");
        assert!(err.contains(&file), "the map is named: {err}");

        let legacy = with(
            "hio-legacy-regs.json",
            r#""target":"/somewhere/private/board/default.toml","#,
        );
        let err = run(&legacy).unwrap_err();
        assert!(
            err.contains("--target-file /somewhere/private/board/default.toml"),
            "{err}"
        );
        assert!(!err.contains("not a target name"), "{err}");

        let named = with(
            "hio-named-regs.json",
            r#""target":"digilent/arty-a7-35","target_source":"name","#,
        );
        let target = run(&named).unwrap().unwrap();
        assert_eq!(target.name, "digilent/arty-a7-35");
    }

    /// The value a `count` writes to `dmcontrol`: `haltreq`, the hart split
    /// into `hartsello` and `hartselhi`, and `dmactive`.
    #[test]
    fn a_count_halts_the_hart_it_is_given() {
        assert_eq!(halt_dmcontrol(0), 0x8000_0001);
        assert_eq!(halt_dmcontrol(3), 0x8003_0001);
        assert_eq!(halt_dmcontrol(0x3ff), 0x83ff_0001);
        assert_eq!(halt_dmcontrol(0x400), 0x8000_0041);
    }

    #[test]
    fn a_hart_is_a_number_or_all() {
        assert_eq!(parse_hart("all"), Ok(HartChoice::All));
        assert_eq!(parse_hart("3"), Ok(HartChoice::One(3)));
        assert_eq!(parse_hart("0x10"), Ok(HartChoice::One(16)));
        assert!(parse_hart("every").unwrap_err().contains("`all`"));
    }

    /// `cpu boot` gives the card only whole entries; the parts of an entry at
    /// the ends go through the window, which reads the entry first.
    #[test]
    fn a_boot_write_splits_at_entries() {
        // Aligned on both ends: all whole entries.
        assert_eq!(split_entries(0, 4096, 64), (0, 4096, 0));
        // An ELF segment of 4804 bytes, then its zeros from 0x12c4.
        assert_eq!(split_entries(0, 4804, 64), (0, 4800, 4));
        assert_eq!(split_entries(0x12c4, 4108, 64), (60, 4032, 16));
        // Inside one entry: only the head.
        assert_eq!(split_entries(4, 8, 64), (8, 0, 0));
        assert_eq!(split_entries(4, 60, 64), (60, 0, 0));
        // Ends exactly on an entry.
        assert_eq!(split_entries(4, 124, 64), (60, 64, 0));
        assert_eq!(split_entries(0, 0, 64), (0, 0, 0));
        // Entries of one word.
        assert_eq!(split_entries(6, 10, 4), (2, 8, 0));
    }

    /// `cpu boot --verify` names the first byte that differs, by its DUT
    /// address, and zeros are compared as zeros.
    #[test]
    fn a_boot_check_names_the_first_byte_that_differs() {
        assert!(compare("mem", 0x9000_0003, &[1, 2, 3], Fill::Bytes(&[1, 2, 3])).is_ok());
        let err = compare("mem", 0x9000_0003, &[1, 9, 3], Fill::Bytes(&[1, 2, 3])).unwrap_err();
        assert!(
            err.starts_with("0x90000004 in `mem` reads 0x09, but the ELF puts 0x02"),
            "{err}"
        );
        assert!(compare("mem", 0x10, &[0; 8], Fill::Zeros(8)).is_ok());
        let err = compare("mem", 0x10, &[0, 0, 0xa5], Fill::Zeros(3)).unwrap_err();
        assert!(
            err.starts_with("0x12 in `mem` reads 0xa5, but the ELF puts 0x00"),
            "{err}"
        );
    }

    #[test]
    fn the_dna_is_read_only_when_the_register_has_the_stated_length() {
        // A shift register of `len` bits holding `dna`: what comes out is
        // the DNA, then what was shifted in.
        let shift = |dna: u128, len: usize, tdi: &[bool]| -> Vec<bool> {
            (0..tdi.len())
                .map(|k| {
                    if k < len {
                        (dna >> k) & 1 == 1
                    } else {
                        tdi[k - len]
                    }
                })
                .collect()
        };
        let dna = 0x4002_0000_0123_4567_89ab_cdef_u128;
        let tdi = dna_tdi(96);
        assert_eq!(split_dna(&shift(dna, 96, &tdi), 96), (dna, DNA_MARK));
        assert_ne!(split_dna(&shift(dna, 95, &tdi), 96).1, DNA_MARK);
        assert_ne!(split_dna(&shift(dna, 97, &tdi), 96).1, DNA_MARK);
    }

    /// Every short help fits on one line.
    ///
    /// clap takes the whole first paragraph of a doc comment as the short
    /// help, so a long first paragraph makes the `-h` list long. Put details
    /// after a blank line; they show in `--help`.
    #[test]
    fn the_short_help_of_everything_fits_on_one_line() {
        const LIMIT: usize = 72;

        fn check(cmd: &clap::Command, path: &str) {
            for arg in cmd.get_arguments() {
                if let Some(help) = arg.get_help() {
                    let text = help.to_string();
                    assert!(
                        !text.contains('\n') && text.chars().count() <= LIMIT,
                        "{path} --{}: short help is {} chars, over {LIMIT}.\n  {text}\n\
                         Put the first sentence on its own line and leave a blank \
                         /// line before the rest.",
                        arg.get_id(),
                        text.chars().count()
                    );
                }
            }
            for sub in cmd.get_subcommands() {
                if let Some(about) = sub.get_about() {
                    let text = about.to_string();
                    assert!(
                        !text.contains('\n') && text.chars().count() <= LIMIT,
                        "{path} {}: short help is {} chars, over {LIMIT}.\n  {text}\n\
                         Put the first sentence on its own line and leave a blank \
                         /// line before the rest.",
                        sub.get_name(),
                        text.chars().count()
                    );
                }
                check(sub, sub.get_name());
            }
        }

        check(&Cli::command(), "hio");
    }

    /// Every shell gets a script that names the subcommands. The format is
    /// clap_complete's job; this only checks that new subcommands appear.
    #[test]
    fn every_shell_gets_a_script_that_mentions_the_subcommands() {
        for shell in [
            Shell::Bash,
            Shell::Zsh,
            Shell::Fish,
            Shell::Elvish,
            Shell::PowerShell,
        ] {
            let mut out = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "hio", &mut out);
            let text = String::from_utf8(out).unwrap();
            for name in ["memtest", "drain", "program", "completions"] {
                assert!(text.contains(name), "{shell} script lacks `{name}`");
            }
        }
    }

    #[test]
    fn a_tag_is_a_name_and_a_value() {
        let ok = tags_of(&["bench=gcc".into(), "interval=3".into(), "note=a,b=c".into()]).unwrap();
        assert_eq!(
            ok,
            [
                ("bench".to_string(), "gcc".to_string()),
                ("interval".to_string(), "3".to_string()),
                ("note".to_string(), "a,b=c".to_string()),
            ]
        );
        for (bad, says) in [
            ("bench", "no `=`"),
            ("=gcc", "letters, digits"),
            ("a b=1", "letters, digits"),
            ("cycles=1", "a column already"),
        ] {
            let e = tags_of(&[bad.into()]).unwrap_err();
            assert!(e.contains(says), "{bad}: {e}");
        }
        let e = tags_of(&["a=1".into(), "a=2".into()]).unwrap_err();
        assert!(e.contains("twice"), "{e}");
    }

    #[test]
    fn a_record_goes_to_csv_or_json_lines_only() {
        let at = |p: &str| record_format(std::path::Path::new(p));
        assert_eq!(at("r.csv"), Ok(RecordFormat::Csv));
        assert_eq!(at("r.jsonl"), Ok(RecordFormat::JsonLines));
        assert!(at("r.json").unwrap_err().contains(".jsonl"));
        assert!(at("r").is_err());
    }

    /// A CSV file gets its header once, and refuses rows under another one.
    #[test]
    fn records_are_added_under_one_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.csv");
        let rec = |bench: &str, between: Option<u64>| {
            vec![
                ("bench".to_string(), Field::Text(bench.to_string())),
                ("cycles".to_string(), Field::Num(100)),
                (
                    "count_between".to_string(),
                    between.map_or(Field::Empty, Field::Num),
                ),
            ]
        };
        append_record(&path, RecordFormat::Csv, &rec("gcc", Some(7))).unwrap();
        append_record(&path, RecordFormat::Csv, &rec("a \"b\", c", None)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "bench,cycles,count_between\ngcc,100,7\n\"a \"\"b\"\", c\",100,\n"
        );
        let other = vec![("cycles".to_string(), Field::Num(1))];
        let e = append_record(&path, RecordFormat::Csv, &other).unwrap_err();
        assert!(e.contains("other columns"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 3);

        let path = dir.path().join("r.jsonl");
        append_record(&path, RecordFormat::JsonLines, &rec("gcc", Some(7))).unwrap();
        append_record(&path, RecordFormat::JsonLines, &rec("mcf", None)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["bench"], "gcc");
        assert_eq!(lines[0]["count_between"], 7);
        assert!(lines[1]["count_between"].is_null());
        assert!(
            text.starts_with("{\"bench\":\"gcc\",\"cycles\":100,"),
            "{text}"
        );
    }
}
