/* Code that only `--bench` (q2nd::perf) and `--script` (q2nd::script) run,
 * gathered into its own output section, which platform/resident.rs leaves
 * out of the locked set. Given to GNU ld with -T for Q2 builds (build.rs);
 * INSERT keeps the default script for everything else.
 *
 * Rust's v0 mangling spells a q2nd path as `..._4q2nd4perf...`, and every
 * function sits in its own `.text.<symbol>` input section (also
 * `.text.hot.`/`.text.unlikely.` with PGO). The patterns match functions of
 * the two modules, their closures and async state machines, and generic code
 * instantiated for their types when the symbol spells the path out (not after
 * a back-reference). ld parses -T scripts before the default script, so these
 * input sections are assigned here before the default `.text` rule sees
 * them (ld manual, INSERT). */
SECTIONS
{
  .q2tools :
  {
    *(.text.*_4q2nd4perf*)
    *(.text.*_4q2nd6script*)
  }
}
INSERT BEFORE .text;

/* Post-startup cold crates and screens placed after .text so startup/Home code
 * packs into fewer contiguous 128 KiB SquashFS blocks. Still executable and
 * pinned on-fault by platform/resident.rs (which skips only .q2tools and
 * unwind tables). */
SECTIONS
{
  .q2cold :
  {
    *(.text.*symphonia*)
    *(.text.*6claxon*)
    *(.text.*6lewton*)
    *(.text.*5hound*)
    *(.text.*4opus*)
    *(.text.*5sonic*)
    *(.text.*9zune_jpeg*)
    *(.text.*10image_webp*)
    *(.text.*3png*)
    *(.text.*3gif*)
    *(.text.*6flate2*)
    *(.text.*11miniz_oxide*)
    *(.text.*8fdeflate*)
    *(.text.*4ring*)
    *(.text.*5q2_bt*)
    *(.text.*_4q2nd12radio_import*)
    *(.text.*_4q2nd5audio5radio*)
    *(.text.*_4q2nd5audio6decode*)
    *(.text.*_4q2nd5audio6autoeq*)
    *(.text.*_4q2nd7library9downloads*)
    *(.text.*_4q2nd7library14offline_groups*)
    *(.text.*_4q2nd7library14shelf_auto_sync*)
    *(.text.*_4q2nd7library12shelf_browse*)
    *(.text.*_4q2nd7library13art_migration*)
    *(.text.*_4q2nd7library8art_pack*)
    *(.text.*_4q2nd7library9book_info*)
    *(.text.*_4q2nd2ui7screens8settings*)
    *(.text.*_4q2nd2ui7screens5radio*)
    *(.text.*_4q2nd2ui7screens7storage*)
    *(.text.*_4q2nd2ui7screens9tailscale*)
    *(.text.*_4q2nd2ui7screens9bluetooth*)
    *(.text.*_4q2nd2ui7screens4wifi*)
    *(.text.*_4q2nd2ui7screens6autoeq*)
    *(.text.*_4q2nd2ui7screens9book_info*)
    *(.text.*_4q2nd2ui7screens13spoken_browse*)
    *(.text.*_4q2nd2ui7screens11now_playing*)
  }
}
INSERT AFTER .text;
