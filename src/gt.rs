//! `gt` bundles: a GT on a board lane, owned by the harness.
//!
//! A bundle names a lane (`qsfp_a.0`); the target's `[gt]` says which GT
//! channel and pins it is, and which reference clock the channel's quad has.
//! The harness builds one GT IP per quad, so the lanes are grouped by quad
//! here.
//!
//! GTH on UltraScale and GTY on UltraScale+ are built, at line rates the
//! quad PLL makes with a whole divider (9.8 to 16.375 Gb/s), with each quad
//! on its own reference clock. Everything else is refused with the reason.

use miette::Diagnostic;
use thiserror::Error;

use crate::manifest::{Backing, Manifest};
use crate::target::Target;

/// The line rate of 10GBASE-R, in Gb/s: a `gt` bundle runs at it unless it
/// sets `line_gbps`.
pub const LINE_RATE_GBPS: f64 = 10.3125;

/// The data width between the harness and the GT. The GT is raw (no
/// gearbox), so the user clock is the line rate over this width.
pub const USER_DATA_BITS: usize = 64;

/// The GT's user clock (`usrclk2`) in MHz: 161.1328125 at 10.3125 Gb/s.
pub fn user_clock_mhz(line_gbps: f64) -> f64 {
    line_gbps * 1000.0 / USER_DATA_BITS as f64
}

/// How the quad's PLL (QPLL0) makes `line_gbps` from `refclk_mhz`: `(N, M)`
/// with line rate = refclk × N / M, N from 16 to 160 and M from 1 to 4.
/// The PLL runs at the line rate itself, so that must lie in its range, 9.8
/// to 16.375 GHz. GTH has no fractional divider, so most pairs have no
/// answer: 10.3125 Gb/s from 100 MHz needs N = 103.125. Vivado 2021.2
/// accepts exactly these reference clocks for 10.3125 Gb/s. GTY has a
/// fractional divider, but the harness does not set it, so the same rule
/// holds for both.
pub fn qpll(line_gbps: f64, refclk_mhz: f64) -> Option<(u32, u32)> {
    let vco = line_gbps * 1000.0;
    if !(60.0..=820.0).contains(&refclk_mhz) || !(9800.0..=16375.0).contains(&vco) {
        return None;
    }
    (1..=4u32).find_map(|m| {
        let n = vco * f64::from(m) / refclk_mhz;
        let whole = n.round();
        ((16.0..=160.0).contains(&whole) && (n - whole).abs() < 1e-6 * n)
            .then_some((whole as u32, m))
    })
}

/// The line rate nearest `line_gbps` that `refclk_mhz` makes, if any: a fix
/// to offer when the asked one cannot be made.
fn nearest_rate(line_gbps: f64, refclk_mhz: f64) -> Option<f64> {
    let n = (line_gbps * 1000.0 / refclk_mhz).round();
    let rate = refclk_mhz * n / 1000.0;
    qpll(rate, refclk_mhz).map(|_| rate)
}

/// The families with GTs, whether they are UltraScale+, and the GT type a
/// quad has when the target does not say (`None`: it must say). Kintex and
/// Zynq UltraScale+ have devices with GTH, with GTY, or with both.
const GT_FAMILIES: &[(&str, bool, Option<GtType>)] = &[
    ("virtexu", false, Some(GtType::Gth)),
    ("kintexu", false, Some(GtType::Gth)),
    ("virtexuplus", true, Some(GtType::Gty)),
    ("kintexuplus", true, None),
    ("zynquplus", true, None),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtType {
    /// GTHE3, in UltraScale devices.
    Gth,
    /// GTYE4, in Virtex UltraScale+ devices.
    Gty,
}

impl GtType {
    /// The prefix of the IP's preset (`GTH-10GBASE-R`) and of its port names
    /// (`gthrxp_in`).
    pub fn name(self) -> &'static str {
        match self {
            GtType::Gth => "gth",
            GtType::Gty => "gty",
        }
    }

    /// The width of the `TXDIFFCTRL` port.
    pub fn tx_diffctrl_bits(self) -> u32 {
        match self {
            GtType::Gth => 4,
            GtType::Gty => 5,
        }
    }

    /// The reference clock input buffer of the GT's generation.
    pub fn refclk_buffer(self) -> &'static str {
        match self {
            GtType::Gth => "IBUFDS_GTE3",
            GtType::Gty => "IBUFDS_GTE4",
        }
    }
}

/// One GT IP: the lanes of one quad.
#[derive(Debug, Clone, PartialEq)]
pub struct QuadPlan {
    /// The bank number, as the target writes it (`226`).
    pub bank: String,
    pub gt: GtType,
    /// The bank whose pins carry the reference clock: this one, or the one
    /// `refclk_from` names.
    pub refclk_bank: String,
    /// How many quads up (+) or down (-) the reference clock comes from.
    pub refclk_offset: i32,
    /// `0` or `1`: which `MGTREFCLK` input of `refclk_bank`.
    pub refclk_index: u32,
    pub refclk_pin_p: String,
    pub refclk_mhz: f64,
    /// One for the quad: the IP has one PLL.
    pub line_gbps: f64,
    /// In the order of the IP's channel vectors: the lowest site first.
    pub lanes: Vec<LanePlan>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LanePlan {
    pub bundle: String,
    /// As the manifest writes it (`qsfp_a.0`).
    pub lane: String,
    /// The channel site without the type (`X0Y7`).
    pub channel: String,
    pub rx_p: String,
    pub tx_p: String,
    pub tx_diffctrl: u32,
    /// The bundle runs a 10GBASE-R PCS, and its XGMII goes to the DUT.
    pub pcs: bool,
}

impl QuadPlan {
    /// The module name of the GT IP. Veryl does not see it, so it carries the
    /// `hns_` prefix by hand.
    pub fn ip_name(&self) -> String {
        format!("hns_gt_{}", self.bank)
    }

    /// The GT's user clock (`usrclk2`) in MHz.
    pub fn user_clock_mhz(&self) -> f64 {
        user_clock_mhz(self.line_gbps)
    }

    /// The wrapper around the IP and its receive clock buffers.
    pub fn wrap_name(&self) -> String {
        format!("hns_gt_{}_wrap", self.bank)
    }

    /// The module of the reference clock buffer this quad uses.
    pub fn refclk_name(&self) -> String {
        format!("hns_gt_refclk_{}", self.refclk_bank)
    }

    /// How the GT IP names the reference clock of a channel: `clk1`, or
    /// `clk1+1` for the one of the quad above.
    pub fn refclk_source(&self) -> String {
        match self.refclk_offset {
            0 => format!("clk{}", self.refclk_index),
            n => format!("clk{}{n:+}", self.refclk_index),
        }
    }
}

/// The reference clocks the quads use, one per bank, each by the first quad
/// that uses it.
pub fn refclks(quads: &[QuadPlan]) -> Vec<&QuadPlan> {
    let mut seen: Vec<&QuadPlan> = Vec::new();
    for quad in quads {
        if !seen.iter().any(|q| q.refclk_bank == quad.refclk_bank) {
            seen.push(quad);
        }
    }
    seen
}

#[derive(Debug, Error, Diagnostic)]
pub enum GtError {
    #[error("[bundle.{bundle}] is a `gt`, but target `{target}` has no `[gt]`")]
    #[diagnostic(
        code(harness::gt::target_has_no_gt),
        help(
            "The target description lists the board's GT lanes under `[gt.cage.<name>]` and their reference clocks under `[gt.quad.<bank>]`. Add them from the board's schematic, or pick a target that has them."
        )
    )]
    TargetHasNoGt { bundle: String, target: String },

    #[error("[bundle.{bundle}] is a `gt`, but the GTs of `{family}` are not supported yet")]
    #[diagnostic(
        code(harness::gt::family_unsupported),
        help(
            "Only GTH on UltraScale (`virtexu`, `kintexu`) and GTY on UltraScale+ (`virtexuplus`, `kintexuplus`, `zynquplus`) are built so far. The GT IP and its ports differ by GT type, so another one is not guessed."
        )
    )]
    FamilyUnsupported { bundle: String, family: String },

    #[error("target `{target}`: `[gt.quad.{bank}]` does not say its GT type")]
    #[diagnostic(
        code(harness::gt::gt_type_missing),
        help(
            "On `{family}` the device decides whether a quad is GTH or GTY, and some devices have both, so it is not guessed. Add `type = \"gty\"` or `type = \"gth\"` to `[gt.quad.{bank}]`, from the device's datasheet or the quad name Vivado shows (`GTY_Quad_{bank}`)."
        )
    )]
    GtTypeMissing {
        target: String,
        bank: String,
        family: String,
    },

    #[error("target `{target}`: `[gt.quad.{bank}]` type = \"{value}\" is not `gth` or `gty`")]
    #[diagnostic(
        code(harness::gt::gt_type_unknown),
        help("Write `type = \"gth\"` or `type = \"gty\"`, as Vivado names the quad.")
    )]
    GtTypeUnknown {
        target: String,
        bank: String,
        value: String,
    },

    #[error("[bundle.{bundle}] is in quad {bank}, a {gt} quad, which is not built yet")]
    #[diagnostic(
        code(harness::gt::gt_type_not_built),
        help(
            "Only GTHE3 (UltraScale) and GTYE4 (UltraScale+) are built so far. The other types take other IP settings and primitives, so they are not guessed. Use a lane in another quad."
        )
    )]
    GtTypeNotBuilt {
        bundle: String,
        bank: String,
        gt: String,
    },

    #[error("[bundle.{bundle}] lane = \"{lane}\" is not `<cage>.<lane>`")]
    #[diagnostic(
        code(harness::gt::lane_malformed),
        help(
            "Write the cage name and the lane number, such as `qsfp_a.0`. The cages of `{target}`: {cages}."
        )
    )]
    LaneMalformed {
        bundle: String,
        lane: String,
        target: String,
        cages: String,
    },

    #[error("[bundle.{bundle}] lane = \"{lane}\": target `{target}` has no cage `{cage}`")]
    #[diagnostic(
        code(harness::gt::unknown_cage),
        help("The cages of `{target}`: {cages}.")
    )]
    UnknownCage {
        bundle: String,
        lane: String,
        cage: String,
        target: String,
        cages: String,
    },

    #[error("[bundle.{bundle}] lane = \"{lane}\": cage `{cage}` has {count} lane(s)")]
    #[diagnostic(
        code(harness::gt::unknown_lane),
        help("Lanes count from 0, so `{cage}` has `{cage}.0` to `{cage}.{last}`.")
    )]
    UnknownLane {
        bundle: String,
        lane: String,
        cage: String,
        count: usize,
        last: usize,
    },

    #[error("lane `{lane}` is used by both [bundle.{first}] and [bundle.{second}]")]
    #[diagnostic(
        code(harness::gt::lane_twice),
        help("A lane has one GT channel, so one bundle drives it. Give one of them another lane.")
    )]
    LaneTwice {
        lane: String,
        first: String,
        second: String,
    },

    #[error("target `{target}`: lane {index} of `[gt.cage.{cage}]` lacks {missing}")]
    #[diagnostic(
        code(harness::gt::lane_incomplete),
        help(
            "Each lane needs `quad` (the bank), `channel` (the GT channel site, such as `X0Y7`), `rx_p` and `tx_p`. They come from the schematic; Vivado gives the site of a pin with `get_sites -of [get_package_pins <pin>]`."
        )
    )]
    LaneIncomplete {
        target: String,
        cage: String,
        index: usize,
        missing: String,
    },

    #[error("target `{target}`: `[gt.cage.{cage}]` has no `tx_diffctrl`")]
    #[diagnostic(
        code(harness::gt::tx_diffctrl_missing),
        help(
            "The transmitter swing depends on the board's channel, so it is not defaulted. It goes to the GT's `TXDIFFCTRL` port, {bits} bits on this GT. Take it from the board's reference design."
        )
    )]
    TxDiffctrlMissing {
        target: String,
        cage: String,
        bits: u32,
    },

    #[error(
        "target `{target}`: `[gt.cage.{cage}]` tx_diffctrl = {value} does not fit in {bits} bits"
    )]
    #[diagnostic(
        code(harness::gt::tx_diffctrl_too_wide),
        help(
            "`TXDIFFCTRL` is {bits} bits on this GT, so the largest value is {max}. A wider value is cut short by the port, which is how a swing ends up at its smallest."
        )
    )]
    TxDiffctrlTooWide {
        target: String,
        cage: String,
        value: u32,
        bits: u32,
        max: u32,
    },

    #[error("target `{target}`: lane `{lane}` is in quad {bank}, which has no `[gt.quad.{bank}]`")]
    #[diagnostic(
        code(harness::gt::quad_not_described),
        help(
            "Add `[gt.quad.{bank}]` with the quad's reference clock: `refclk = {{ index = 0, pin_p = \"..\", freq_mhz = 156.25 }}`."
        )
    )]
    QuadNotDescribed {
        target: String,
        lane: String,
        bank: String,
    },

    #[error(
        "target `{target}`: `[gt.quad.{bank}]` borrows the reference clock of quad {from}, which is not within two quads of it"
    )]
    #[diagnostic(
        code(harness::gt::refclk_from_too_far),
        help(
            "A GT quad can use the reference clock of a quad at most two above or below it in the same column. Name such a quad in `refclk_from`, or a lane in a quad with its own `refclk`."
        )
    )]
    RefclkFromTooFar {
        target: String,
        bank: String,
        from: String,
    },

    #[error(
        "target `{target}`: `[gt.quad.{bank}]` borrows the reference clock of quad {from}, which has no `refclk` of its own"
    )]
    #[diagnostic(
        code(harness::gt::refclk_from_has_none),
        help(
            "A reference clock is passed on only once: name the quad whose pins carry it. Add `[gt.quad.{from}] refclk = {{ index, pin_p, freq_mhz }}` if it has one, or point `refclk_from` at the quad that does."
        )
    )]
    RefclkFromHasNone {
        target: String,
        bank: String,
        from: String,
    },

    #[error(
        "target `{target}`: `[gt.quad.{bank}] refclk_from = {from}`, but the channels say quad {from} is {sites} quads away, not {banks}"
    )]
    #[diagnostic(
        code(harness::gt::refclk_from_disagrees),
        help(
            "The GT IP is told how many quads up or down the clock comes from. It is taken from the bank numbers, and here the channel sites of the two quads disagree with them. Check the banks and channels in the target description against the device."
        )
    )]
    RefclkFromDisagrees {
        target: String,
        bank: String,
        from: String,
        banks: i64,
        sites: i64,
    },

    #[error("target `{target}`: `[gt.quad.{bank}]` has neither `refclk` nor `refclk_from`")]
    #[diagnostic(
        code(harness::gt::quad_has_no_refclk),
        help(
            "A GT needs a reference clock. Give the quad's own (`refclk = {{ index, pin_p, freq_mhz }}`), or the bank it borrows one from (`refclk_from`)."
        )
    )]
    QuadHasNoRefclk { target: String, bank: String },

    #[error("target `{target}`: the `refclk` of `[gt.quad.{bank}]` lacks {missing}")]
    #[diagnostic(
        code(harness::gt::refclk_incomplete),
        help(
            "`refclk` needs `index` (0 or 1: `MGTREFCLK0` or `MGTREFCLK1`), `pin_p` and `freq_mhz`, all from the schematic."
        )
    )]
    RefclkIncomplete {
        target: String,
        bank: String,
        missing: String,
    },

    #[error("[bundle.{bundle}]: quad {bank}'s {mhz} MHz reference clock cannot make {gbps} Gb/s")]
    #[diagnostic(
        code(harness::gt::refclk_rate),
        help(
            "The quad's PLL makes reference clock × N / M, with N from 16 to 160 and M from 1 to 4, between 9.8 and 16.375 Gb/s. The harness uses no fractional divider. {fix} If the board's value is not certain, measure it first: the `refclk` register of a `gt` bundle counts it."
        )
    )]
    RefclkRate {
        bundle: String,
        bank: String,
        mhz: f64,
        gbps: f64,
        fix: String,
    },

    #[error(
        "[bundle.{bundle}] runs at {gbps} Gb/s, but [bundle.{other}] in the same quad {bank} runs at {other_gbps} Gb/s"
    )]
    #[diagnostic(
        code(harness::gt::line_rates_differ),
        help(
            "The harness builds one GT IP per quad, and it has one PLL. Give both the same `line_gbps`, or use lanes in different quads."
        )
    )]
    LineRatesDiffer {
        bundle: String,
        other: String,
        bank: String,
        gbps: f64,
        other_gbps: f64,
    },

    #[error("[bundle.{bundle}] is in quad {bank}, which PCIe uses")]
    #[diagnostic(
        code(harness::gt::shares_pcie_quad),
        help(
            "The harness's PCIe takes {lanes} lane(s) starting at `{gt_quad}`, so quads {quads} are taken. Use a lane in another quad, or another transport."
        )
    )]
    SharesPcieQuad {
        bundle: String,
        bank: String,
        lanes: u32,
        gt_quad: String,
        quads: String,
    },

    #[error("target `{target}`: entry {index} of `[gt.cage.{cage}] drive` lacks {missing}")]
    #[diagnostic(
        code(harness::gt::drive_incomplete),
        help(
            "Each entry needs `name` (it names the top's port), `pin`, `standard` (the I/O standard, such as `LVCMOS18`) and `value` (0 or 1). They come from the schematic."
        )
    )]
    DriveIncomplete {
        target: String,
        cage: String,
        index: usize,
        missing: String,
    },

    #[error("target `{target}`: `[gt.cage.{cage}] drive` name `{name}` cannot name a port")]
    #[diagnostic(
        code(harness::gt::drive_name),
        help(
            "The top's port is `o_gt_{cage}_<name>`, so the name takes lowercase letters, digits and `_`, starts with a letter, and is used once in the cage."
        )
    )]
    DriveName {
        target: String,
        cage: String,
        name: String,
    },

    #[error("target `{target}`: `[gt.cage.{cage}] drive` `{name}` has value = {value}")]
    #[diagnostic(
        code(harness::gt::drive_value),
        help("The pin is held at a constant level, so the value is 0 or 1.")
    )]
    DriveValue {
        target: String,
        cage: String,
        name: String,
        value: i64,
    },
}

/// A control pin of a cage that the harness holds at a constant
/// (`[gt.cage.<name>] drive`), such as an SFP's TX disable.
#[derive(Debug, Clone, PartialEq)]
pub struct CagePin {
    pub cage: String,
    pub name: String,
    pub pin: String,
    pub standard: String,
    pub value: bool,
}

impl CagePin {
    /// The top's output port.
    pub fn port(&self) -> String {
        format!("o_gt_{}_{}", self.cage, self.name)
    }
}

/// The control pins of the cages the `gt` bundles use, each cage once. A
/// cage no bundle uses keeps its pins free. Call it after `resolve`, which
/// checks the lanes.
pub fn cage_pins(manifest: &Manifest, target: &Target) -> Result<Vec<CagePin>, GtError> {
    let Some(board) = hns_targets::gt(target) else {
        return Ok(Vec::new());
    };
    let mut used: Vec<&str> = manifest
        .bundle
        .values()
        .filter(|b| b.backing == Backing::Gt)
        .filter_map(|b| b.lane.as_deref())
        .filter_map(|lane| lane.split_once('.').map(|(cage, _)| cage))
        .collect();
    used.sort_unstable();
    used.dedup();
    let mut pins: Vec<CagePin> = Vec::new();
    for cage_name in used {
        let Some(cage) = board.cages.get(cage_name) else {
            continue;
        };
        for (index, drive) in cage.drive.iter().enumerate() {
            let (Some(name), Some(pin), Some(standard), Some(value)) =
                (&drive.name, &drive.pin, &drive.standard, drive.value)
            else {
                let missing: Vec<&str> = [
                    ("name", drive.name.is_none()),
                    ("pin", drive.pin.is_none()),
                    ("standard", drive.standard.is_none()),
                    ("value", drive.value.is_none()),
                ]
                .iter()
                .filter(|(_, absent)| *absent)
                .map(|(key, _)| *key)
                .collect();
                return Err(GtError::DriveIncomplete {
                    target: target.name.clone(),
                    cage: cage_name.to_string(),
                    index,
                    missing: missing.join(", "),
                });
            };
            let well_formed = name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            let twice = pins.iter().any(|p| p.cage == cage_name && &p.name == name);
            if !well_formed || twice {
                return Err(GtError::DriveName {
                    target: target.name.clone(),
                    cage: cage_name.to_string(),
                    name: name.clone(),
                });
            }
            let value = match value {
                0 => false,
                1 => true,
                _ => {
                    return Err(GtError::DriveValue {
                        target: target.name.clone(),
                        cage: cage_name.to_string(),
                        name: name.clone(),
                        value,
                    });
                }
            };
            pins.push(CagePin {
                cage: cage_name.to_string(),
                name: name.clone(),
                pin: pin.clone(),
                standard: standard.clone(),
                value,
            });
        }
    }
    Ok(pins)
}

/// The GT bundles, checked against the target and grouped by quad (lowest
/// bank first). Empty when there is none.
///
/// `pcie` is whether the harness builds its own PCIe: then the quads it takes
/// are refused.
pub fn resolve(manifest: &Manifest, target: &Target, pcie: bool) -> Result<Vec<QuadPlan>, GtError> {
    let bundles: Vec<(&String, &String, f64)> = manifest
        .bundle
        .iter()
        .filter(|(_, b)| b.backing == Backing::Gt)
        .map(|(name, b)| {
            (
                name,
                b.lane.as_ref().expect("Manifest::validate requires lane"),
                b.line_gbps.unwrap_or(LINE_RATE_GBPS),
            )
        })
        .collect();
    let Some((first, _, _)) = bundles.first() else {
        return Ok(Vec::new());
    };

    let family = &target.head.device.family;
    let Some((plus, family_type)) = GT_FAMILIES
        .iter()
        .find(|(f, _, _)| f == family)
        .map(|(_, plus, t)| (*plus, *t))
    else {
        return Err(GtError::FamilyUnsupported {
            bundle: (*first).clone(),
            family: family.clone(),
        });
    };
    let Some(board) = hns_targets::gt(target) else {
        return Err(GtError::TargetHasNoGt {
            bundle: (*first).clone(),
            target: target.name.clone(),
        });
    };
    let cages = || {
        let names: Vec<String> = board.cages.keys().map(|c| format!("`{c}`")).collect();
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    };
    let taken = if pcie { pcie_quads(target) } else { None };

    let mut used: Vec<(String, String)> = Vec::new();
    let mut quads: Vec<QuadPlan> = Vec::new();
    for (bundle, lane, gbps) in bundles {
        let Some((cage_name, index)) = lane
            .split_once('.')
            .and_then(|(c, i)| i.parse::<usize>().ok().map(|i| (c, i)))
        else {
            return Err(GtError::LaneMalformed {
                bundle: bundle.clone(),
                lane: lane.clone(),
                target: target.name.clone(),
                cages: cages(),
            });
        };
        let Some(cage) = board.cages.get(cage_name) else {
            return Err(GtError::UnknownCage {
                bundle: bundle.clone(),
                lane: lane.clone(),
                cage: cage_name.to_string(),
                target: target.name.clone(),
                cages: cages(),
            });
        };
        let Some(described) = cage.lanes.get(index) else {
            return Err(GtError::UnknownLane {
                bundle: bundle.clone(),
                lane: lane.clone(),
                cage: cage_name.to_string(),
                count: cage.lanes.len(),
                last: cage.lanes.len().saturating_sub(1),
            });
        };
        if let Some((_, other)) = used.iter().find(|(l, _)| l == lane) {
            return Err(GtError::LaneTwice {
                lane: lane.clone(),
                first: other.clone(),
                second: bundle.clone(),
            });
        }
        used.push((lane.clone(), bundle.clone()));

        let missing: Vec<&str> = [
            ("quad", described.quad.is_none()),
            (
                "channel",
                described.channel.as_deref().and_then(site_y).is_none(),
            ),
            ("rx_p", described.rx_p.is_none()),
            ("tx_p", described.tx_p.is_none()),
        ]
        .iter()
        .filter(|(_, absent)| *absent)
        .map(|(key, _)| *key)
        .collect();
        if !missing.is_empty() {
            return Err(GtError::LaneIncomplete {
                target: target.name.clone(),
                cage: cage_name.to_string(),
                index,
                missing: missing
                    .iter()
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }
        let bank = described.quad.clone().expect("checked above");
        let Some(quad) = board.quads.get(&bank) else {
            return Err(GtError::QuadNotDescribed {
                target: target.name.clone(),
                lane: lane.clone(),
                bank,
            });
        };
        let gt_type = match quad.gt_type.as_deref() {
            None => family_type.ok_or_else(|| GtError::GtTypeMissing {
                target: target.name.clone(),
                bank: bank.clone(),
                family: family.clone(),
            })?,
            Some(value) => match (value, plus) {
                ("gth", false) => GtType::Gth,
                ("gty", true) => GtType::Gty,
                ("gth" | "gty", _) => {
                    return Err(GtError::GtTypeNotBuilt {
                        bundle: bundle.clone(),
                        bank,
                        gt: format!("{}E{}", value.to_uppercase(), if plus { 4 } else { 3 }),
                    });
                }
                _ => {
                    return Err(GtError::GtTypeUnknown {
                        target: target.name.clone(),
                        bank,
                        value: value.to_string(),
                    });
                }
            },
        };
        let bits = gt_type.tx_diffctrl_bits();
        let Some(tx_diffctrl) = cage.tx_diffctrl else {
            return Err(GtError::TxDiffctrlMissing {
                target: target.name.clone(),
                cage: cage_name.to_string(),
                bits,
            });
        };
        if tx_diffctrl >= 1 << bits {
            return Err(GtError::TxDiffctrlTooWide {
                target: target.name.clone(),
                cage: cage_name.to_string(),
                value: tx_diffctrl,
                bits,
                max: (1 << bits) - 1,
            });
        }

        let (refclk, refclk_bank, refclk_offset) = match (&quad.refclk, &quad.refclk_from) {
            (Some(refclk), _) => (refclk, bank.clone(), 0),
            (None, Some(from)) => {
                let far = || GtError::RefclkFromTooFar {
                    target: target.name.clone(),
                    bank: bank.clone(),
                    from: from.clone(),
                };
                // Bank numbers go up with the quad's Y in a column, and the IP
                // counts the quads up (+) or down (-) from the borrower.
                let offset = match (from.parse::<i64>(), bank.parse::<i64>()) {
                    (Ok(f), Ok(b)) if f != b && (f - b).abs() <= 2 => f - b,
                    _ => return Err(far()),
                };
                let Some(source) = board.quads.get(from) else {
                    return Err(far());
                };
                let Some(refclk) = &source.refclk else {
                    return Err(GtError::RefclkFromHasNone {
                        target: target.name.clone(),
                        bank: bank.clone(),
                        from: from.clone(),
                    });
                };
                // Where a lane of the source quad is described, its site must
                // agree with the bank numbers.
                let quad_y = |channel: &str| site_y(channel).map(|y| i64::from(y / 4));
                let mine = described.channel.as_deref().and_then(quad_y);
                let theirs = board
                    .cages
                    .values()
                    .flat_map(|c| &c.lanes)
                    .find(|l| l.quad.as_deref() == Some(from.as_str()))
                    .and_then(|l| l.channel.as_deref())
                    .and_then(quad_y);
                if let (Some(mine), Some(theirs)) = (mine, theirs)
                    && theirs - mine != offset
                {
                    return Err(GtError::RefclkFromDisagrees {
                        target: target.name.clone(),
                        bank: bank.clone(),
                        from: from.clone(),
                        banks: offset,
                        sites: theirs - mine,
                    });
                }
                (refclk, from.clone(), offset as i32)
            }
            (None, None) => {
                return Err(GtError::QuadHasNoRefclk {
                    target: target.name.clone(),
                    bank,
                });
            }
        };
        let missing: Vec<&str> = [
            ("index", !matches!(refclk.index, Some(0 | 1))),
            ("pin_p", refclk.pin_p.is_none()),
            ("freq_mhz", refclk.freq_mhz.is_none()),
        ]
        .iter()
        .filter(|(_, absent)| *absent)
        .map(|(key, _)| *key)
        .collect();
        if !missing.is_empty() {
            return Err(GtError::RefclkIncomplete {
                target: target.name.clone(),
                bank,
                missing: missing
                    .iter()
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }
        let mhz = refclk.freq_mhz.expect("checked above");
        if qpll(gbps, mhz).is_none() {
            let fix = match nearest_rate(gbps, mhz) {
                Some(rate) => format!(
                    "From {mhz} MHz it makes `line_gbps = {rate}`, for example; that is enough for a loopback, but a link to other equipment needs the rate that equipment runs at."
                ),
                None => "Use a lane whose quad has another reference clock.".to_string(),
            };
            return Err(GtError::RefclkRate {
                bundle: bundle.clone(),
                bank,
                mhz,
                gbps,
                fix,
            });
        }
        if let Some((lanes, gt_quad, banks)) = &taken
            && banks.contains(&bank)
        {
            return Err(GtError::SharesPcieQuad {
                bundle: bundle.clone(),
                bank,
                lanes: *lanes,
                gt_quad: gt_quad.clone(),
                quads: banks.join(", "),
            });
        }

        let plan = LanePlan {
            bundle: bundle.clone(),
            lane: lane.clone(),
            channel: described.channel.clone().expect("checked above"),
            rx_p: described.rx_p.clone().expect("checked above"),
            tx_p: described.tx_p.clone().expect("checked above"),
            tx_diffctrl,
            pcs: manifest.bundle[bundle.as_str()].pcs.is_some(),
        };
        match quads.iter_mut().find(|q| q.bank == bank) {
            Some(q) if q.line_gbps != gbps => {
                return Err(GtError::LineRatesDiffer {
                    bundle: bundle.clone(),
                    other: q.lanes[0].bundle.clone(),
                    bank,
                    gbps,
                    other_gbps: q.line_gbps,
                });
            }
            Some(q) => q.lanes.push(plan),
            None => quads.push(QuadPlan {
                bank,
                gt: gt_type,
                refclk_bank,
                refclk_offset,
                refclk_index: refclk.index.expect("checked above"),
                refclk_pin_p: refclk.pin_p.clone().expect("checked above"),
                refclk_mhz: mhz,
                line_gbps: gbps,
                lanes: vec![plan],
            }),
        }
    }

    for quad in &mut quads {
        quad.lanes
            .sort_by_key(|l| site_y(&l.channel).expect("checked above"));
    }
    quads.sort_by(|a, b| a.bank.cmp(&b.bank));
    Ok(quads)
}

/// The Y of a site such as `X0Y7`. The GT IP orders its channel vectors by it.
pub fn site_y(site: &str) -> Option<u32> {
    let rest = site.strip_prefix('X')?;
    let (x, y) = rest.split_once('Y')?;
    x.parse::<u32>().ok()?;
    y.parse().ok()
}

/// The quads the harness's PCIe may take: `(lanes, gt_quad, banks)`.
///
/// `gt_quad` (`GTH_Quad_232`) names where lane 0 is. Whether the other lanes
/// go up or down from it depends on the device, so both sides are counted:
/// it refuses a little more than it must, never less.
fn pcie_quads(target: &Target) -> Option<(u32, String, Vec<String>)> {
    let pcie = hns_targets::pcie(target);
    let gt_quad = pcie.gt_quad?;
    let lanes = pcie.lanes?;
    let bank: i64 = gt_quad.rsplit('_').next()?.parse().ok()?;
    let reach = i64::from(lanes.div_ceil(4)) - 1;
    let banks = (bank - reach..=bank + reach)
        .map(|b| b.to_string())
        .collect();
    Some((lanes, gt_quad, banks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target_from(toml: &str) -> Target {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.toml");
        std::fs::write(&path, toml).unwrap();
        let target = crate::target::load_file(&path, &[]).unwrap();
        std::mem::forget(dir);
        target
    }

    fn manifest(toml: &str) -> Manifest {
        toml::from_str(toml).unwrap()
    }

    const HEAD: &str = r#"
[board]
provider = "test"
name = "gt"
[device]
vendor = "xilinx"
family = "virtexu"
part = "xcvu095-ffva2104-2-e"
[clocks.sys]
freq_mhz = 100
diff = false
pin = "A1"
standard = "LVCMOS18"
"#;

    const GT: &str = r#"
[gt.quad.225]
refclk = { index = 1, pin_p = "P10", freq_mhz = 156.25 }
[gt.quad.224]
refclk_from = 225
[gt.quad.227]
refclk = { index = 1, pin_p = "R10", freq_mhz = 100 }
[gt.cage.qsfp_a]
lanes = [
  { quad = 225, channel = "X0Y9", rx_p = "K2", tx_p = "K6" },
  { quad = 225, channel = "X0Y8", rx_p = "L4", tx_p = "L8" },
]
tx_diffctrl = 12
[gt.cage.qsfp_b]
lanes = [{ quad = 224, channel = "X0Y5", rx_p = "M2", tx_p = "M6" }]
tx_diffctrl = 12
drive = [
  { name = "tx_disable_b", pin = "B1", standard = "LVCMOS18", value = 1 },
  { name = "lpmode", pin = "B2", standard = "LVCMOS18", value = 0 },
]
[gt.cage.qsfp_c]
lanes = [{ quad = 227, channel = "X0Y13", rx_p = "N2", tx_p = "N6" }]
tx_diffctrl = 12
"#;

    fn board() -> Target {
        target_from(&format!("{HEAD}{GT}"))
    }

    fn bundles(lanes: &[(&str, &str)]) -> Manifest {
        let mut text = String::from("[dut]\nmodule = \"top\"\n");
        for (name, lane) in lanes {
            text.push_str(&format!(
                "[bundle.{name}]\nbacking = \"gt\"\nlane = \"{lane}\"\n"
            ));
        }
        manifest(&text)
    }

    #[test]
    fn lanes_of_one_quad_share_an_ip_in_site_order() {
        let quads = resolve(
            &bundles(&[("a0", "qsfp_a.0"), ("a1", "qsfp_a.1")]),
            &board(),
            false,
        )
        .unwrap();
        assert_eq!(quads.len(), 1);
        let quad = &quads[0];
        assert_eq!(quad.bank, "225");
        assert_eq!(quad.ip_name(), "hns_gt_225");
        assert_eq!((quad.refclk_index, quad.refclk_pin_p.as_str()), (1, "P10"));
        // X0Y8 before X0Y9: the IP's vectors go by site.
        let order: Vec<&str> = quad.lanes.iter().map(|l| l.bundle.as_str()).collect();
        assert_eq!(order, ["a1", "a0"]);
        assert_eq!(quad.lanes[1].tx_diffctrl, 12);
    }

    #[test]
    fn the_pll_makes_only_whole_multiples() {
        // What Vivado 2021.2 accepts for 10.3125 Gb/s, and what it refuses.
        for mhz in [103.125, 128.90625, 156.25, 161.1328125, 322.265625] {
            assert!(qpll(LINE_RATE_GBPS, mhz).is_some(), "{mhz}");
        }
        for mhz in [100.0, 125.0] {
            assert!(qpll(LINE_RATE_GBPS, mhz).is_none(), "{mhz}");
        }
        assert_eq!(qpll(10.0, 100.0), Some((100, 1)));
        assert_eq!(qpll(LINE_RATE_GBPS, 156.25), Some((66, 1)));
        // Below the PLL's range, and a reference clock out of range.
        assert!(qpll(5.0, 100.0).is_none());
        assert!(qpll(10.0, 50.0).is_none());
        assert_eq!(nearest_rate(LINE_RATE_GBPS, 100.0), Some(10.3));
        assert!((user_clock_mhz(LINE_RATE_GBPS) - 161.1328125).abs() < 1e-9);
    }

    #[test]
    fn a_bundle_picks_its_line_rate() {
        let rated = |lanes: &[(&str, &str, Option<f64>)]| {
            let mut text = String::from("[dut]\nmodule = \"top\"\n");
            for (name, lane, gbps) in lanes {
                text.push_str(&format!(
                    "[bundle.{name}]\nbacking = \"gt\"\nlane = \"{lane}\"\n"
                ));
                if let Some(gbps) = gbps {
                    text.push_str(&format!("line_gbps = {gbps:?}\n"));
                }
            }
            resolve(&manifest(&text), &board(), false)
        };
        // Bank 227 is described at 100 MHz: 10.0 Gb/s, not 10GBASE-R.
        let quads = rated(&[("c", "qsfp_c.0", Some(10.0))]).unwrap();
        assert_eq!(quads[0].line_gbps, 10.0);
        assert!((quads[0].user_clock_mhz() - 156.25).abs() < 1e-9);
        let quads = rated(&[("a", "qsfp_a.0", None)]).unwrap();
        assert_eq!(quads[0].line_gbps, LINE_RATE_GBPS);
        // One PLL per quad: one rate per quad.
        assert!(matches!(
            rated(&[("a0", "qsfp_a.0", None), ("a1", "qsfp_a.1", Some(12.5))]).unwrap_err(),
            GtError::LineRatesDiffer { .. }
        ));
        let Err(GtError::RefclkRate { fix, .. }) = rated(&[("c", "qsfp_c.0", None)]) else {
            panic!("100 MHz cannot make 10.3125 Gb/s");
        };
        assert!(fix.contains("`line_gbps = 10.3`"), "{fix}");
    }

    #[test]
    fn a_quad_borrows_the_reference_clock_of_a_neighbour() {
        let quads = resolve(
            &bundles(&[("a", "qsfp_a.0"), ("b", "qsfp_b.0")]),
            &board(),
            false,
        )
        .unwrap();
        let b = quads.iter().find(|q| q.bank == "224").unwrap();
        assert_eq!((b.refclk_bank.as_str(), b.refclk_offset), ("225", 1));
        assert_eq!((b.refclk_pin_p.as_str(), b.refclk_mhz), ("P10", 156.25));
        assert_eq!(b.refclk_source(), "clk1+1");
        assert_eq!(b.refclk_name(), "hns_gt_refclk_225");
        let a = quads.iter().find(|q| q.bank == "225").unwrap();
        assert_eq!(a.refclk_source(), "clk1");
        // One buffer for the two quads.
        assert_eq!(refclks(&quads).len(), 1);

        let lane_in = |bank: &str, channel: &str, from: &str| {
            let text = format!(
                "{HEAD}{GT}[gt.quad.{bank}]\nrefclk_from = {from}\n[gt.cage.x]\nlanes = [{{ quad = {bank}, channel = \"{channel}\", rx_p = \"A2\", tx_p = \"A6\" }}]\ntx_diffctrl = 12\n"
            );
            resolve(&bundles(&[("x", "x.0")]), &target_from(&text), false)
        };
        // Two quads up is in reach, three is not.
        assert_eq!(
            lane_in("223", "X0Y0", "225").unwrap()[0].refclk_source(),
            "clk1+2"
        );
        assert!(matches!(
            lane_in("228", "X0Y20", "225").unwrap_err(),
            GtError::RefclkFromTooFar { .. }
        ));
        assert!(matches!(
            lane_in("226", "X0Y12", "230").unwrap_err(),
            GtError::RefclkFromTooFar { .. }
        ));
        // 224 borrows too: a clock is passed on once.
        assert!(matches!(
            lane_in("223", "X0Y0", "224").unwrap_err(),
            GtError::RefclkFromHasNone { .. }
        ));
        // Bank 226 is one above 225, but X0Y16 is two quads above X0Y8.
        assert!(matches!(
            lane_in("226", "X0Y16", "225").unwrap_err(),
            GtError::RefclkFromDisagrees {
                banks: -1,
                sites: -2,
                ..
            }
        ));
    }

    #[test]
    fn a_cage_in_use_holds_its_control_pins() {
        let pins = cage_pins(&bundles(&[("b", "qsfp_b.0")]), &board()).unwrap();
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[0].port(), "o_gt_qsfp_b_tx_disable_b");
        assert_eq!((pins[0].pin.as_str(), pins[0].value), ("B1", true));
        assert_eq!((pins[1].name.as_str(), pins[1].value), ("lpmode", false));
        // A cage no bundle uses keeps its pins free.
        assert!(
            cage_pins(&bundles(&[("a", "qsfp_a.0")]), &board())
                .unwrap()
                .is_empty()
        );

        let drive = |entry: &str| {
            let text = format!(
                "{HEAD}{}",
                GT.replace(
                    "  { name = \"lpmode\", pin = \"B2\", standard = \"LVCMOS18\", value = 0 },\n",
                    &format!("  {entry},\n"),
                )
            );
            cage_pins(&bundles(&[("b", "qsfp_b.0")]), &target_from(&text))
        };
        assert!(matches!(
            drive("{ name = \"lpmode\", pin = \"B2\", value = 0 }").unwrap_err(),
            GtError::DriveIncomplete { missing, .. } if missing == "standard"
        ));
        assert!(matches!(
            drive("{ name = \"LPMode\", pin = \"B2\", standard = \"LVCMOS18\", value = 0 }")
                .unwrap_err(),
            GtError::DriveName { .. }
        ));
        assert!(matches!(
            drive("{ name = \"tx_disable_b\", pin = \"B2\", standard = \"LVCMOS18\", value = 0 }")
                .unwrap_err(),
            GtError::DriveName { .. }
        ));
        assert!(matches!(
            drive("{ name = \"lpmode\", pin = \"B2\", standard = \"LVCMOS18\", value = 2 }")
                .unwrap_err(),
            GtError::DriveValue { value: 2, .. }
        ));
    }

    #[test]
    fn no_gt_bundle_needs_nothing_from_the_target() {
        let target = target_from(HEAD);
        assert!(resolve(&bundles(&[]), &target, false).unwrap().is_empty());
    }

    #[test]
    fn what_the_target_cannot_give_is_refused() {
        let err = |lanes: &[(&str, &str)], target: &Target| {
            resolve(&bundles(lanes), target, false).unwrap_err()
        };
        assert!(matches!(
            err(&[("p", "qsfp_a.0")], &target_from(HEAD)),
            GtError::TargetHasNoGt { .. }
        ));
        assert!(matches!(
            err(&[("p", "qsfp_a")], &board()),
            GtError::LaneMalformed { .. }
        ));
        assert!(matches!(
            err(&[("p", "sfp.0")], &board()),
            GtError::UnknownCage { .. }
        ));
        assert!(matches!(
            err(&[("p", "qsfp_a.2")], &board()),
            GtError::UnknownLane { count: 2, .. }
        ));
        assert!(matches!(
            err(&[("p", "qsfp_a.0"), ("q", "qsfp_a.0")], &board()),
            GtError::LaneTwice { .. }
        ));
        // Bank 227 is described at 100 MHz here.
        assert!(matches!(
            err(&[("p", "qsfp_c.0")], &board()),
            GtError::RefclkRate { .. }
        ));
        let other = target_from(&format!("{}{GT}", HEAD.replace("virtexu", "artix7")));
        assert!(matches!(
            err(&[("p", "qsfp_a.0")], &other),
            GtError::FamilyUnsupported { .. }
        ));
    }

    #[test]
    fn board_facts_are_never_defaulted() {
        let no_swing = target_from(&format!(
            "{HEAD}{}",
            GT.replace("tx_diffctrl = 12\n[gt.cage.qsfp_b]", "[gt.cage.qsfp_b]")
        ));
        assert!(matches!(
            resolve(&bundles(&[("p", "qsfp_a.0")]), &no_swing, false).unwrap_err(),
            GtError::TxDiffctrlMissing { bits: 4, .. }
        ));
        let wide = target_from(&format!(
            "{HEAD}{}",
            GT.replacen("tx_diffctrl = 12", "tx_diffctrl = 16", 1)
        ));
        assert!(matches!(
            resolve(&bundles(&[("p", "qsfp_a.0")]), &wide, false).unwrap_err(),
            GtError::TxDiffctrlTooWide { max: 15, .. }
        ));
        let no_site = target_from(&format!("{HEAD}{}", GT.replace("channel = \"X0Y9\", ", "")));
        let err = resolve(&bundles(&[("p", "qsfp_a.0")]), &no_site, false).unwrap_err();
        assert!(
            matches!(&err, GtError::LaneIncomplete { missing, .. } if missing == "`channel`"),
            "{err:?}"
        );
        let no_pin = target_from(&format!("{HEAD}{}", GT.replace("pin_p = \"P10\", ", "")));
        assert!(matches!(
            resolve(&bundles(&[("p", "qsfp_a.0")]), &no_pin, false).unwrap_err(),
            GtError::RefclkIncomplete { .. }
        ));
    }

    #[test]
    fn virtex_ultrascale_plus_builds_gty() {
        let plus = |swing: &str| {
            target_from(&format!(
                "{}{}",
                HEAD.replace("virtexu", "virtexuplus"),
                GT.replacen("tx_diffctrl = 12", swing, 1)
            ))
        };
        let quads = resolve(
            &bundles(&[("p", "qsfp_a.0")]),
            &plus("tx_diffctrl = 16"),
            false,
        )
        .unwrap();
        assert_eq!(quads[0].gt, GtType::Gty);
        assert_eq!(quads[0].lanes[0].tx_diffctrl, 16);
        // TXDIFFCTRL is 5 bits on GTY.
        assert!(matches!(
            resolve(
                &bundles(&[("p", "qsfp_a.0")]),
                &plus("tx_diffctrl = 32"),
                false
            )
            .unwrap_err(),
            GtError::TxDiffctrlTooWide { max: 31, .. }
        ));
    }

    #[test]
    fn where_the_family_does_not_decide_the_target_states_the_type() {
        let kintex = |quad_type: &str| {
            target_from(&format!(
                "{}{}",
                HEAD.replace("virtexu", "kintexuplus"),
                GT.replacen("[gt.quad.225]\n", &format!("[gt.quad.225]\n{quad_type}"), 1)
            ))
        };
        let lane = bundles(&[("p", "qsfp_a.0")]);
        assert!(matches!(
            resolve(&lane, &kintex(""), false).unwrap_err(),
            GtError::GtTypeMissing { .. }
        ));
        let quads = resolve(&lane, &kintex("type = \"gty\"\n"), false).unwrap();
        assert_eq!(quads[0].gt, GtType::Gty);
        // GTHE4 and GTYE3 are other IP settings: not guessed from the ones built.
        let Err(GtError::GtTypeNotBuilt { gt, .. }) =
            resolve(&lane, &kintex("type = \"gth\"\n"), false)
        else {
            panic!("GTH on UltraScale+ is not built");
        };
        assert_eq!(gt, "GTHE4");
        let ultrascale_gty = target_from(&format!(
            "{HEAD}{}",
            GT.replacen("[gt.quad.225]\n", "[gt.quad.225]\ntype = \"gty\"\n", 1)
        ));
        assert!(matches!(
            resolve(&lane, &ultrascale_gty, false).unwrap_err(),
            GtError::GtTypeNotBuilt { .. }
        ));
        assert!(matches!(
            resolve(&lane, &kintex("type = \"gtx\"\n"), false).unwrap_err(),
            GtError::GtTypeUnknown { .. }
        ));
    }

    #[test]
    fn a_quad_of_the_harness_pcie_is_refused() {
        let pcie = "[pcie]\nlanes = 8\ngt_quad = \"GTH_Quad_226\"\n";
        let target = target_from(&format!("{HEAD}{pcie}{GT}"));
        let manifest = bundles(&[("p", "qsfp_a.0")]);
        // Without the harness's PCIe, the quad is free.
        assert!(resolve(&manifest, &target, false).is_ok());
        assert!(matches!(
            resolve(&manifest, &target, true).unwrap_err(),
            GtError::SharesPcieQuad { .. }
        ));
    }

    #[test]
    fn a_site_gives_its_y() {
        assert_eq!(site_y("X0Y15"), Some(15));
        assert_eq!(site_y("X1Y0"), Some(0));
        assert_eq!(site_y("GTHE3_CHANNEL_X0Y7"), None);
        assert_eq!(site_y("X0"), None);
    }
}
