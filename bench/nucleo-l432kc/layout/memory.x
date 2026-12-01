/* STM32L432KC: 256 KiB flash, 48 KiB SRAM1 (the 16 KiB SRAM2 at 0x10000000 is
 * not used). build.rs appends sites.x or sites-strip.x, which place rtlog's
 * site descriptors, and writes the result to OUT_DIR/memory.x. */
MEMORY
{
  FLASH : ORIGIN = 0x08000000, LENGTH = 256K
  RAM   : ORIGIN = 0x20000000, LENGTH = 48K
}
