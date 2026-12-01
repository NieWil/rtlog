#!/usr/bin/env python3
"""Build the NUCLEO-L432KC benchmark firmware and compare footprints.

Builds bench/nucleo-l432kc for rtlog, rtlog with the `strip` feature and defmt
(timing images, to flash), then the same with the `footprint` feature (only
the four log calls both loggers have) and the harness alone, and prints flash
and static RAM above that baseline as a markdown table. Section sizes come
from llvm-size (the llvm-tools-preview rustup component). Cycles per call are
measured on the board: see docs/stm32-defmt.md.

usage: scripts/defmt_bench.py [--out report.md] [--opt-level s]

--opt-level overrides the firmware's `opt-level = 3` for every build of the
run, images to flash included.

The ELF files to flash are copied to bench/nucleo-l432kc/target/images/.
"""
import argparse
import pathlib
import shutil
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
BENCH = ROOT / "bench" / "nucleo-l432kc"
TARGET = "thumbv7em-none-eabihf"
FLASH = (".vector_table", ".text", ".rodata", ".data")
SITES = ("linkme_SITES", "linkm2_SITES", "rtlog_strs")
RAM = (".data", ".bss", ".uninit")
FLASH_ORIGIN = 0x08000000


def llvm_size():
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    host = next(l.split(": ")[1] for l in subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
                if l.startswith("host: "))
    return pathlib.Path(sysroot) / "lib" / "rustlib" / host / "bin" / "llvm-size"


def build(features, image, opt=None):
    cmd = ["cargo", "build", "-q", "--release", "--features", features]
    if opt:
        cmd += ["--config", 'profile.release.opt-level="%s"' % opt]
    subprocess.check_call(cmd, cwd=BENCH)
    images = BENCH / "target" / "images"
    images.mkdir(parents=True, exist_ok=True)
    elf = images / (image + ".elf")
    shutil.copyfile(BENCH / "target" / TARGET / "release" / "rtlog-bench-l432kc", elf)
    sizes, addrs = {}, {}
    for line in subprocess.check_output([str(llvm_size()), "-A", str(elf)], text=True).splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[1].isdigit():
            sizes[parts[0]] = int(parts[1])
            addrs[parts[0]] = int(parts[2])
    # Descriptor sections count as flash only where the linker script loads
    # them; with the `strip` feature they stay in the ELF file.
    loaded = [s for s in SITES if addrs.get(s, 0) >= FLASH_ORIGIN]
    return {
        "flash": sum(sizes.get(s, 0) for s in FLASH) + sum(sizes.get(s, 0) for s in loaded),
        "ram": sum(sizes.get(s, 0) for s in RAM),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out")
    ap.add_argument("--opt-level")
    a = ap.parse_args()
    for logger in ("rtlog", "rtlog-strip", "defmt"):
        build(logger, logger, a.opt_level)
    base = build("baseline", "footprint-baseline", a.opt_level)
    rows = [("No logger (harness alone)", base)]
    for label, logger in (("rtlog", "rtlog"), ("rtlog, `strip` feature", "rtlog-strip"),
                          ("defmt with defmt-rtt", "defmt")):
        rows.append((label, build(logger + ",footprint", "footprint-" + logger, a.opt_level)))
    lines = [
        "| Image | Flash | Static RAM | Flash above baseline | RAM above baseline |",
        "| --- | ---: | ---: | ---: | ---: |",
    ]
    for label, v in rows:
        lines.append("| %s | %s | %s | %s | %s |" % (
            label, f"{v['flash']:,}", f"{v['ram']:,}",
            f"{v['flash'] - base['flash']:,}", f"{v['ram'] - base['ram']:,}"))
    report = "\n".join(lines) + "\n"
    print(report, end="")
    if a.out:
        pathlib.Path(a.out).write_text(report)


if __name__ == "__main__":
    main()
