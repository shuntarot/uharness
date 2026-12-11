# dut.xdc: bounds on the clock crossings inside this DUT.
#
# The harness constrains only the synchronizers it put in itself. This DUT
# crosses between the window clock and the GT clocks in its own frame FIFOs
# and counts, so it bounds those here. Bounded, not cut: each path gets the
# period of the faster clock (the GT user clock, 6.206 ns at 10.3125 Gb/s),
# so a crossing that skips a synchronizer still fails timing.
#
# The harness reads this file with -unmanaged, so it may use Tcl such as `if`.

set period 6.206

# The frame FIFOs: the reset and Gray pointer synchronizers, and the RAM into
# the reader's register when the RAM is LUTRAM (block RAM keeps it inside).
foreach fifo {u_txq u_rxq} {
    set sync [get_cells -hier -filter "IS_SEQUENTIAL && NAME =~ */$fifo/u_*_sync/*rg_reg*"]
    if {![llength $sync]} {
        puts "WARNING: the synchronizers of $fifo were not found; its crossing is unconstrained"
        continue
    }
    set_max_delay -datapath_only -from [get_clocks *] -to $sync $period
    set_property ASYNC_REG TRUE $sync
    set ram [get_cells -hier -filter "IS_PRIMITIVE && NAME =~ */$fifo/*ram_reg*"]
    set q   [get_cells -hier -filter "IS_SEQUENTIAL && NAME =~ */$fifo/*q_reg*"]
    if {[llength $ram] && [llength $q]} {
        set_max_delay -datapath_only -from $ram -to $q $period
    }
}

# The counts: a Gray-coded flop into a synchronizer.
foreach count {u_tx_frames u_tx_aborts u_rx_frames u_rx_crc u_rx_errors u_rx_dropped} {
    set sync [get_cells -hier -filter "IS_SEQUENTIAL && NAME =~ */$count/u_sync/*rg_reg*"]
    if {![llength $sync]} {
        puts "WARNING: the synchronizer of $count was not found; its crossing is unconstrained"
        continue
    }
    set_max_delay -datapath_only -from [get_clocks *] -to $sync $period
    set_property ASYNC_REG TRUE $sync
}
