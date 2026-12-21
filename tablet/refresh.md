# Choosing a refresh area on EY21

A small edit can arrive in a full-screen Wayland buffer. The last image
successfully presented to the panel is the reference. Compare after grayscale
quantization to avoid refreshing when two colors produce the same shade.

## Existing approaches

* [Linux KMS damage clips](https://docs.kernel.org/gpu/drm-kms.html#damage-tracking)
  describe changed rectangles. A driver can combine or expand them. A complete
  backing image is still needed after mode changes or lost state. Folio uses a
  framebuffer ioctl with the same separation between damage and hardware bounds.
* [EPDiy's high-level renderer](https://github.com/vroland/epdiy/blob/main/src/highlevel.c)
  compares front and back buffers, crops the difference, and skips an empty
  update. This suits clients that redraw more than they change. EY21 already
  has a controller working buffer, so the host only packs the new shade.
* [KOReader's UI manager](https://github.com/koreader/koreader/blob/master/frontend/ui/uimanager.lua)
  separates UI feedback, text, fast and flashing refreshes. Applications
  understand the interaction. The compositor sees all windows and can enforce
  a common policy. This informs the optional reading and typing intents.
* [PineNote typing mode](https://github.com/CVERInc/pinenote) uses a fast
  monochrome waveform during typing, then waits for idle before clearing.
  A useful follow-up here would be to queue only heavily edited regions and
  clean them after a pause. The PineNote's panel, controller and waveform
  tables differ from the EY21. Keep the EY21 calibrated GC16 table until
  a separate bench test verifies another mode.
* [UC8179 ghost simulation](https://github.com/serialx/eink-qemu/blob/main/eink-qemu/ghosting/README.md)
  illustrates why visual calibration matters. A transition count is a
  proxy for ghosting. A photo sequence with a gray reference would let us
  compare residual ink for black-to-white and gray-to-gray changes on this
  panel. Controller completion alone cannot show that difference.

## Current policy

1. Coalesce commits for 90 ms while reading, 135 ms by default or 330 ms
   with the keyboard visible or a typing hint. The deadline starts with the
   first commit, so continuous input cannot postpone the update indefinitely.
2. Compare the visible 758 bytes of each 768-byte row. Combine close rows.
   For a bounding box above one eighth of the screen, consider dividing at
   a vertical gap. Use two scans only when the combined area is less than
   half the single box and the update budget permits both. A lone bounding
   box covering more than half the panel becomes a full refresh.
3. The kernel validates portrait coordinates and packs the rotated rectangle
   into coherent memory. Round outward on an eight-pixel grid, clipped to
   1024 by 758. Small changes use partial GC16. The first image and a
   manual Clean initialize the whole display. An app clean hint on a small
   change uses the full waveform inside its rectangle.
4. A grid of 32 by 32 pixel cells costs 1,536 bytes of counters. A region
   touching a cell at four times the configured interval gets a local full
   waveform. The default is 48 local touches. The separate 12-update global
   counter advances only for whole-panel updates. Setting the interval to
   zero disables both periodic policies. A full scan resets local counts.
   These thresholds are initial engineering choices, pending optical tests.
5. The typing path skips decorative scripts. Other scripted passes compare
   against the actual preceding intermediate image so that the final pass
   restores pixels even outside the original application damage.

Run bash chainload/display/test-regions.sh from emu for the native geometry
test. The ARM panel tests exercise clipping, padding, splitting, full redraw
and manual cleaning. Inspect the driver's dimensions, update mode, LUT
completion, underruns and panel power-off in dmesg during a hardware test.

## What to try for lower latency

The measured cost of a GC16 update is nearly independent of rectangle
area on this display. For the v6 trial, two 32 by 32 updates each took
600 ms and the Home refresh took 610 ms. A split scan is a tradeoff
between disturbing fewer pixels and waiting twice. Test the following
changes individually, keeping the same text, temperature and light level.

1. **Classify actual pixel transitions.** [FBInk's waveform notes](https://github.com/NiLuJe/FBInk/blob/master/fbink.h)
   distinguish DU for black or white targets, A2 for binary transitions
   and GC16 for arbitrary gray. [The EY21 waveform](../chainload/panel-notes.md)
   contains eight modes. Verify the board-specific mapping and temperature
   range before adding a fast path. The v6 Foot captures before and after
   running the command id differed at 2,303 pixels. Of those, 1,224 ended
   at intermediate shades. All 16 levels occurred in the changed pixels.
   Using a binary waveform for all terminal text would lose antialiasing.
   Start with a solid cursor on blank paper, keeping normal text on GC16.
2. **Retain only the newest pending image.** During a 600 ms synchronous
   ioctl the compositor cannot dispatch input. Move panel submission to
   one worker, use one replaceable pending buffer, and compare each new
   frame against the last completed one. Keep scripted passes atomic.
   Never cancel the restore frame. A packed grayscale buffer costs
   786,432 bytes. Reject the extra allocation if measured input latency
   does not improve.
3. **Defer local cleaning to a pause.** Test a per-cell cost based on
   reversals and change magnitude. A blinking cursor and a whole new line
   need different treatment. Once a cell reaches its budget, fold the
   clean into a nearby edit after idle, with a maximum delay. Check a
   photo of the area before and after. Do not add a fixed periodic flash.
4. **Keep unrelated widgets out of edits.** Pin clock and RAM fields to
   fixed positions. Hold a new status sample briefly during a burst of
   keys and present only its latest value. Compare completion counts
   with a minute boundary in the middle of the same typed sentence.

The first release with region support keeps the calibrated grayscale
mode and synchronous submissions. These four experiments remain proposals.
