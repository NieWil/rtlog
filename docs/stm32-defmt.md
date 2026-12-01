# STM32L432KC: rtlog versus defmt

A benchmark firmware for the ST NUCLEO-L432KC that times the same log calls through rtlog's Rust `no_std` path and through [defmt](https://defmt.ferrous-systems.com) with `defmt-rtt`, with the method of the [Zephyr comparison](stm32-comparison.md): DWT core cycles at 80 MHz, 256 observations per case, interrupts masked around each call.

## Status

**The footprint is measured. The cycles per call are not measured yet:** they need the board, and the firmware has not run on one. Its measuring loop, drop counting and report were run under QEMU 8.2 on an emulated STM32F405 with the clock and UART registers of that part patched in; the STM32L4 clock and UART setup in [`bench/nucleo-l432kc/src/main.rs`](../bench/nucleo-l432kc/src/main.rs) is written from the reference manual and is the part to check first if the board stays silent. QEMU does not model the cycle counter, so no timing below comes from it.

Built with rustc 1.97.0 for `thumbv7em-none-eabihf`, fat LTO, one codegen unit, defmt 1.2.0, defmt-rtt 1.3.1, cortex-m 0.7.10.

## What is compared

| | rtlog | defmt |
| --- | --- | --- |
| Call | `rtlog::info!(to: producer, "value={}", x)` | `defmt::info!("value={=u32}", x)` |
| Buffer | one 1024-byte ring, owned by its producer | defmt-rtt's 1024-byte up channel, shared, behind a critical section |
| Timestamp | one read of `DWT_CYCCNT` per record | one read of `DWT_CYCCNT` per record |
| When the buffer is full | the record is dropped and counted | with no probe attached, the oldest bytes are overwritten |
| Leaving the device | a drain the firmware calls, to any transport | the debug probe reads the buffer through RTT |
| Runtime level filter | yes (`runtime_disabled` row) | no: levels are chosen at compile time |

Cases, each called through a function pointer to a function that is not inlined: no argument, one `u32`, three `u32`, a 7-byte string. Both loggers copy the bytes of the string. The rtlog image also times a disabled call, a span open and close, and a call into a full ring. `{=u32}` is defmt's cheapest form for an integer; `{}` adds a type tag.

The timed interval includes the wrapper: the `baseline` row is its cost, and it is not subtracted. The rtlog ring is drained every 16 observations, outside the timed interval, into a transport that discards the frames. defmt-rtt needs no drain: with no probe attached it wraps. Neither logger formats or transmits inside the timed interval.

These are producer costs in one thread with interrupts masked. They do not show contention: defmt takes a critical section for the whole record, rtlog does not mask interrupts.

## Footprint

`scripts/defmt_bench.py` builds the firmware with the four shared log calls only (`footprint` feature) and prints flash (`.vector_table`, `.text`, `.rodata`, `.data`, and rtlog's descriptors where they are loaded) and static RAM (`.data`, `.bss`, `.uninit`), in bytes.

`opt-level = 3`, the profile of the timing images:

| Image | Flash | Static RAM | Flash above baseline | RAM above baseline |
| --- | ---: | ---: | ---: | ---: |
| No logger (harness alone) | 10,848 | 0 | 0 | 0 |
| rtlog | 14,976 | 1,096 | 4,128 | 1,096 |
| rtlog, `strip` feature | 14,740 | 1,096 | 3,892 | 1,096 |
| defmt with defmt-rtt | 13,384 | 1,088 | 2,536 | 1,088 |

`opt-level = "s"` (`scripts/defmt_bench.py --opt-level s`):

| Image | Flash | Static RAM | Flash above baseline | RAM above baseline |
| --- | ---: | ---: | ---: | ---: |
| No logger (harness alone) | 5,464 | 0 | 0 | 0 |
| rtlog | 7,596 | 1,096 | 2,132 | 1,096 |
| rtlog, `strip` feature | 7,360 | 1,096 | 1,896 | 1,096 |
| defmt with defmt-rtt | 6,428 | 1,088 | 964 | 1,088 |

**defmt is smaller in flash in both profiles:** 1,592 bytes less than rtlog at `opt-level = 3` and 1,168 bytes less at `opt-level = "s"` (1,356 and 932 bytes less than the stripped build). RAM is the two 1024-byte buffers plus 72 and 64 bytes of state. The rtlog image contains the drain (frames to a transport, the drop report), which defmt-rtt leaves to the probe; the per-part split has not been measured.

## Cycles per call

Not measured yet. Run the two timing images on the board as described below and commit the six captures (three resets per logger) as `docs/measurements/stm32-l432kc-defmt-cycles.csv`, with the columns of [`stm32-l432kc-cycles.csv`](measurements/stm32-l432kc-cycles.csv); this section then gets the table.

## Reproduce

Build (any host; needs the `thumbv7em-none-eabihf` target and the `llvm-tools-preview` component):

```sh
rustup target add thumbv7em-none-eabihf
rustup component add llvm-tools-preview
python3 scripts/defmt_bench.py
```

The images are in `bench/nucleo-l432kc/target/images/`: `rtlog.elf`, `rtlog-strip.elf` and `defmt.elf` to flash, and the `footprint-*.elf` files the table is computed from.

Flash one image and let it run without the debugger. With OpenOCD (the Zephyr SDK has one; probe access as in the [Zephyr comparison](stm32-comparison.md#wsl-access-and-capture)):

```sh
openocd -f interface/stlink.cfg -f target/stm32l4x.cfg \
  -c "program bench/nucleo-l432kc/target/images/rtlog.elf verify reset exit"
```

or with probe-rs: `probe-rs download --chip STM32L432KCUx <image>`, then `probe-rs reset --chip STM32L432KCUx`. Do not use `probe-rs run` or `attach` for the defmt image: an attached RTT host switches defmt-rtt to its blocking mode, which is not what is measured.

Capture the report from the ST-LINK serial port (USART2 on PA2, 115200 baud, 8N1):

```sh
stty -F /dev/ttyACM0 115200 raw -echo -ixon -ixoff -crtscts
cat /dev/ttyACM0 | tee rtlog-cycles.csv
```

Press reset after the capture starts. The report begins two seconds later with a line such as `RTLOG_BENCH logger=rtlog core_hz=80000000 timestamp_hz=80000000 samples=256 ring=1024`, then one CSV row per case (`case,min_cycles,median_cycles,p95_cycles,max_cycles,drops`), and ends with `RTLOG_BENCH_DONE`. Stop the capture, flash `defmt.elf` and repeat. Three resets per logger show whether a run repeats.

A readable report at 115200 baud is also the check that the core runs at 80 MHz: the baud rate divider is computed from that frequency.
