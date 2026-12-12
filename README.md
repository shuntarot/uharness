# veryl-harness

A hobby tool for running a single Veryl/SystemVerilog block on a real FPGA,
without writing the boring parts every time.

## harness — build the board around your block

Tell it how the ports connect, pick a board, and it writes the rest: clocks,
the memory controller, a JTAG or PCIe link, constraints, a Makefile and a
register map. This is `examples/hw/dram`, a small AXI4 master on the Arty's
DDR3:

```toml
[dut]
module = "dut_top"

[clock.i_clk]
freq_mhz = 100

[bundle.ctl]
backing = "reg"          # host-visible registers
ports   = ["i_addr", "i_wdata", "i_start_wr", "i_start_rd", "i_sweep",
           "o_rdata", "o_busy", "o_reads", "o_writes", "o_resp"]

[bundle.mem]
backing  = "dram"        # or bram, slave, host_poll_fifo ...
aperture = "32M"
ports    = ["axi"]
```

```bash
veryl harness check --target digilent/arty-a7-35   # checks only, writes nothing
veryl harness gen   --target digilent/arty-a7-35   # writes hns/
make -C hns/syn                                    # bitstream
```

If something cannot work, it says so before you wait an hour for Vivado.

## hio — talk to it

```bash
hio program               # load the bitstream over JTAG
hio id                    # is this the design I think it is?
hio dump                  # every register
hio read  mem_calib       # has the DDR3 calibrated?
hio write mem 0 0xdeadbeef
hio read  mem 0 1
hio memtest mem --size 1024
hio reset --hold          # hold the DUT in reset, memory stays
hio run bringup.hio       # or put it all in a file
```

hio (HostIO) works over JTAG (an FTDI cable) or PCIe, and needs no Vivado.

## Boards

Arty A7-35 and A7-100, PYNQ-Z1, Zybo, VCU118, KCU105, KC705, AS02MC04. The
list, with what each board carries and which ones have run on hardware, is in
[Boards](doc/guide-harness.md#--target-boards). Adding one is a TOML file. No board at
hand: `--target sim` runs the harness in the Veryl simulator, and `hio` talks
to it over a socket.

## Examples

Each one in `examples/hw/` is a project with a `Harness.toml` and a
`bringup.hio`.

| example | what it is |
|---|---|
| `fifo` | `std::fifo`, nothing else: does a board still work? |
| `all` | every backing at once: `reg`, `slave`, `bram`, `host_poll_fifo` |
| `slave` | register files in the DUT: RAM ports of other latencies and widths, APB, AXI4 |
| `bram` | 128 KB of block RAM, reached from the window and from the DUT's port |
| `axi` | an AXI4 master, its memory in the FPGA (`bram`) |
| `dram` | the same master on the board's DDR (`dram`) |
| `dma` | a small DMA engine that copies within a memory; `Harness.dram.toml` puts it on the board's DDR |
| `rocket` | a rocket-chip RISC-V core running a program from DRAM |
| `eth` | Ethernet frames through a 10GBASE-R lane: a MAC on the harness's PCS (needs a board with `[gt]`) |

## Install

```bash
git clone https://github.com/shuntarot/uharness
cd uharness
cargo install --locked --path .             # veryl-harness
cargo install --locked --path crates/host   # hio
```

Both go to `~/.cargo/bin`. With `veryl-harness` on `PATH`, Veryl runs it as
`veryl harness`. A machine that only talks to a board needs `hio` alone.
`cargo build --release` builds both in `target/release` instead, without
installing them.

To remove both, name their packages:

```bash
cargo uninstall harness hns-host
```

Needs `veryl` on `PATH` (the version pinned in `Cargo.toml`), and Vivado for
synthesis. Details: [doc/guide-harness.md](doc/guide-harness.md) for the
manifest and generation, [doc/guide-hio.md](doc/guide-hio.md) for `hio`,
[doc/guide-cpu.md](doc/guide-cpu.md) for running and debugging a CPU,
[doc/hns2.md](doc/hns2.md) for the protocol of `hio serve` and the
simulation.

## License

MIT or Apache-2.0, at your option. Borrowed files keep their own licenses:
`rtl/pcie` (MIT), the bundled `mig.prj` files (Apache-2.0), and the generated
rocket-chip core in `examples/hw/rocket` (Apache-2.0 and BSD-3-Clause).
