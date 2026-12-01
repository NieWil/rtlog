# Performance and size

rtlog's budget is stated in **CPU cycles**. A log call's cost is a cycle count, and its time is cycles ÷ clock: 50 cycles is 15 ns at 3.3 GHz but 500 ns on a 100 MHz MCU. Every report here gives both, and names the clock.

## Cost of a log call

The [`timing`](../examples/timing.rs) example measures each workload in 2 000 batches of 256 calls, with the ring drained between batches. It reports the per-call mean of each batch. It also measures the core clock itself, by timing a chain of dependent adds (one per cycle), so the cycle column doesn't rely on what the OS reports.

CI runs it on an x86-64 runner and on an arm64 runner, and posts the table on the job's summary page: [`timing report (x86_64)` / `timing report (aarch64)`](https://github.com/NieWil/rtlog/actions/workflows/ci.yml).

<!-- timing-table -->
Measured by CI on GitHub-hosted runners (release build) when this page was last updated. The `timing report` jobs post fresh numbers on every run.

| Workload | x86-64: AMD EPYC 7763, 3.19 GHz measured | aarch64: 3.39 GHz measured |
| --- | ---: | ---: |
| Timestamp read (TSC / `CNTVCT_EL0`) | 11.3 ns · 36 cycles | 13.4 ns · 46 cycles |
| W1: `info!("x={} y={}", u32, u32)` | **11.4 ns · 36 cycles** | **13.6 ns · 46 cycles** |
| W2: 6 mixed fields | 12.1 ns · 39 cycles | 13.7 ns · 46 cycles |
| W3: 32-byte string | 12.8 ns · 41 cycles | 13.7 ns · 46 cycles |
| Disabled call | 2.2 ns · 7 cycles | 1.0 ns · 3 cycles |
| W5: 8 threads at once, per thread | 35.3 ns | 25.4 ns |
| Baseline: timestamped `writeln!` into a buffer | 90.6 ns · 289 cycles | 88.3 ns · 299 cycles |
| Ring + drain throughput, one thread | 39.3 M frames/s | 41.1 M frames/s |
<!-- /timing-table -->

A log call costs 6–8× less than formatting the same line, and meets the spec's budget of ≤ 50 cycles per W1 call on both architectures. The `spec rules` CI job reports the figure on every run and warns when it is over (shared runners vary by 10–20 cycles between runs, so the cycle count is not a hard gate; sizes on Cortex-M4F are). Almost all of it is the timestamp read: `RDTSC` and `CNTVCT_EL0` take 30–50 cycles on their own, and the rest of the call (slot reservation, encoding in place in the ring, one release store) runs in their shadow, out of order. To go lower, install a cheaper clock with `rtlog::set_clock` (a cycle counter or a tick).

## Size on a microcontroller

[`size/mcu`](../size/mcu) is a minimal Cortex-M4F firmware built in five variants: no logging, rtlog with 1 and 10 call sites, the 10 call sites with the `strip` feature, and the same 10 messages formatted with `core::fmt`. [`scripts/size_report.py`](../scripts/size_report.py) builds them and reads the section sizes. CI posts the table on the `size (Cortex-M4F)` job page.

| Variant (`thumbv7em-none-eabihf`, `opt-level = "s"`, LTO) | Code | Read-only data | Site descriptors | Flash total | RAM |
| --- | ---: | ---: | ---: | ---: | ---: |
| No logging | 180 B | 0 B | 0 B | 1 204 B | 0 B |
| rtlog, 1 call site | 2 352 B | 52 B | 44 B | 3 472 B | 1 072 B |
| rtlog, 10 call sites | 2 856 B | 196 B | 404 B | 4 480 B | 1 072 B |
| `core::fmt`, same 10 messages | 16 364 B | 2 072 B | 0 B | 19 460 B | 0 B |

- Fixed runtime (ring, drain, encoder): about **2.1 KB** of code.
- Each additional call site: about **56 B** of code, plus a 40 B descriptor that only the host reads.
- RAM: the ring you choose (1 KiB here) plus 48 B of state.
- 10 messages cost **3.3 KB** of flash with rtlog against **18.3 KB** with `core::fmt`: 5.6× smaller.
- With the `strip` feature the descriptors and their strings are not in flash: the 10-call-site firmware takes 3 796 B against 4 536 B unstripped (both built with rustc 1.97.0; the table above is from an earlier compiler), 740 B or 16 % less. [How to strip →](strip.md)

## Tracked over time

The [`bench` workflow](../.github/workflows/bench.yml) sends two sets of numbers to [Bencher](https://bencher.dev), to the project named by the repository variable `BENCHER_PROJECT` (`niewil-s-project`): one point per push to `main`, and a comparison with `main` on each pull request from this repository. It runs only when a push or pull request changes something that can move a number: `crates/`, `examples/`, `size/`, `reference/pingora/`, the two measuring scripts, `Cargo.toml`, `Cargo.lock`, `.cargo/`, a `rust-toolchain` file or the workflow itself. A change to the docs or to `c/` starts no run. A new Rust release can move the numbers without any of these changing; start the workflow by hand ("Run workflow" on its Actions page) to record it.

| Numbers | Source | Varies between runs | On a pull request |
| --- | --- | --- | --- |
| Flash and RAM of the five `size/mcu` variants, fixed runtime code, code per call site (bytes) | `scripts/size_report.py --bmf` | No | Fails when one grows more than 2 % over `main` |
| Instructions per log call for six workloads | `scripts/icount.py --bmf` (callgrind on `examples/icount.rs`) | No | Fails when one grows more than 2 % over `main` |
| Instructions per access-log call in the Pingora reference application, for `log`, `log-buf`, `tracing` and rtlog | `reference/pingora/run.sh` with `PINGORA_BMF` | Not on one machine (within 0.01 %); up to 2 % between CPU models | Fails when one grows more than 5 % over `main` |
| Pingora throughput, 99th percentile and longest access-log call, peak memory | the same run, 3 s on a shared runner | Yes | Recorded only |
| Criterion timings of the log call and the decoder (ns) | `cargo bench` on a shared GitHub runner | By several percent | Reported with a t-test against the history; never fails |

The instruction counts are what makes a speed regression visible on a shared runner: callgrind counts the instructions executed inside each workload function, which does not depend on the machine's load. On x86-64 with rustc 1.97.0 a two-argument call executes 73.5 instructions through an explicit producer and 77.5 into the thread-local ring; a call below the runtime level executes 6. They are instructions, not cycles: they show that the code path grew, not how long it takes. A new compiler release can move them, and then the history on `main` moves with it.

Timings from a shared runner are an indication only. The cycle counts this page quotes come from `examples/timing.rs` on named machines.

The repository secret `BENCHER_API_KEY` holds an API key of that project; the key must belong to the project the workflow sends to, or Bencher answers "Invalid project key". Without the variable and the secret (a fork, for example) the workflow sends to an unclaimed project `rtlog-niewil`, which needs no account.

## In a real application

[`reference/pingora`](../reference/pingora/README.md) puts rtlog under Cloudflare's Pingora proxy, where every request writes an access log record. The access-log call executes 9 351 to 9 965 instructions through `log` with `env_logger` (buffered or not) or through `tracing` with a non-blocking writer, and 313 through rtlog (callgrind, x86-64, rustc 1.97.0, same count on every run): formatting the line is the cost, and it stays on the calling thread whatever writes the file. Inside the running proxy on a 4-vCPU Xeon at 2.30 GHz (shared VM, 32 connections, 4 proxy threads), 99 % of the rtlog calls take under 0.7 µs, against 74 to 164 µs for the text loggers; the proxy serves 6 to 15 % fewer requests with a text access log; peak memory is the same within 1 MiB for no log, `log` and rtlog, and about 3 MiB higher with `tracing`; the log takes 54.9 bytes per request against 139.7. The instruction counts are tracked in Bencher and gate pull requests.

## Measure on your platform

### Linux, macOS, Windows (native)

```sh
cargo run --release -p rtlog-examples --example timing -- --out timing.md
cargo bench -p rtlog --bench log_call          # Criterion, per workload
RUSTFLAGS="-C target-cpu=native" cargo run --release -p rtlog-examples --example timing
```

### Prebuilt demo

The quickest way on a board: download `rtlog-demo-<version>-<target>` from the [releases page](https://github.com/NieWil/rtlog/releases), copy it over and run `./run.sh`. It runs this timing report and a traced app; see [Demo on your device](demo.md).

### Cross-compiling for an ARM, RISC-V or x86 board

Install the target and a linker, build, copy the binary over and run it there. Timing under QEMU is not meaningful, so run it on the real board.

| Board | Target | Linker / toolchain |
| --- | --- | --- |
| Raspberry Pi 4/5, Jetson, Graviton (arm64) | `aarch64-unknown-linux-gnu` | `gcc-aarch64-linux-gnu` |
| Raspberry Pi 2/3 32-bit, i.MX6 (ARMv7) | `armv7-unknown-linux-gnueabihf` | `gcc-arm-linux-gnueabihf` |
| Raspberry Pi Zero/1 (ARMv6) | `arm-unknown-linux-gnueabihf` | `gcc-arm-linux-gnueabihf` |
| VisionFive 2, Milk-V (RISC-V 64) | `riscv64gc-unknown-linux-gnu` | `gcc-riscv64-linux-gnu` |
| 32-bit x86 | `i686-unknown-linux-gnu` | `gcc-multilib` |

```sh
rustup target add aarch64-unknown-linux-gnu
sudo apt install gcc-aarch64-linux-gnu
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
  cargo build --release -p rtlog-examples --example timing --target aarch64-unknown-linux-gnu
scp target/aarch64-unknown-linux-gnu/release/examples/timing pi@board:
ssh pi@board ./timing
```

[`cross`](https://github.com/cross-rs/cross) does the same with a container: `cross build --release -p rtlog-examples --example timing --target armv7-unknown-linux-gnueabihf`. The core clock is measured on x86-64, aarch64 and riscv64. On other architectures the report gives nanoseconds only.

### Microcontrollers

The core builds for `thumbv7m-none-eabi` (Cortex-M3), `thumbv7em-none-eabihf` (M4F/M7), `thumbv8m.main-none-eabihf` (M33) and `riscv32imac-unknown-none-elf`; CI checks all four. To measure cycles on a board, read the DWT cycle counter around a batch of calls:

```rust
let start = unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) }; // DWT_CYCCNT
for i in 0..256u32 { rtlog::info!(to: &mut p, "x={} y={}", i, 7u32); }
let cycles = unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) }.wrapping_sub(start) / 256;
```

An automated on-board cycle test (probe-rs in CI) is on the roadmap. Until it lands, the Cortex-M budget in the spec is a placeholder.

A first manual measurement exists: on an STM32L432KC at 80 MHz the C/Zephyr path takes 447 median cycles for one `u32` and 520 for three (neither figure subtracts the timing wrapper), far above the host figures above. The [STM32 comparison](stm32-comparison.md) has the method, all runs, the comparison with Zephyr's deferred logger (rtlog is faster in every case measured) and the matched flash and RAM sizes. It is a reason to optimise the bare-metal path, not to change the budget. A second firmware compares the Rust `no_std` path with defmt on the same board: its [footprint is measured](stm32-defmt.md) (defmt is 1.2 to 1.6 KB smaller in flash for four call sites), its cycle counts are not yet.

## Release binaries

The [release workflow](../.github/workflows/release.yml) builds the `rtlog` CLI with the `dist` profile (fat LTO, one codegen unit, stripped) for these hosts:

- x86-64, i686, arm64, ARMv7, ARMv6 (static musl);
- riscv64 (glibc);
- macOS on Intel and Apple silicon;
- Windows.

Each host also gets a demo package (`rtlog-demo-<version>-<target>`): the timing, Perfetto quickstart, traced-app and stdout examples with the same profile, a `run.sh` and a [guide](demo.md). It also packages the C/C++ header with the Zephyr module. See [Releases](https://github.com/NieWil/rtlog/releases), and [Releasing](releasing.md) for how a release is cut.
