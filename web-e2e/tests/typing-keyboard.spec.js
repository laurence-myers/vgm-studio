// SPDX-License-Identifier: GPL-2.0-or-later
//
// The Instruments dialog's typing keyboard, under real key events.
//
// A browser says what a key *types* (`KeyboardEvent.key`), and Shift changes
// that: `2` held while Shift goes down comes up as `@`, `;` as `:`. eframe's
// web backend reads only that, so a key let go under Shift either came up under
// another name or -- where the shifted character is not one egui has a key for
// -- did not come up at all, and its note sounded for ever. The app now reads
// where the key is (`KeyboardEvent.code`) as well.
//
// No native test can stand in for this one: they hand the app the events a
// windowing layer would, and the fault was in what this windowing layer hands
// it. So the keys here are pressed, not dispatched.

import { test, expect } from "@playwright/test";
import { boot, dispatch, state, FIXTURE_VGM } from "./helpers.js";

/** The notes the typing keyboard is holding. */
const held = (page) => state(page).then((s) => s.keyboardNotes);

/** Boots, loads an OPL song, and opens Instruments with the keyboard on. */
async function openKeyboard(page) {
  await boot(page);
  const chooser = page.waitForEvent("filechooser");
  await dispatch(page, "OpenFile");
  await (await chooser).setFiles(FIXTURE_VGM);
  await expect.poll(() => state(page).then((s) => s.hasDocument)).toBe(true);

  await dispatch(page, "OpenInstruments");
  await expect.poll(() => state(page).then((s) => s.dialogOpen)).toBe(true);
  await dispatch(page, "TypingKeyboard", true);
  // The canvas takes the keys; the file chooser had the focus last.
  await page.locator("canvas").focus();
}

// The notes of two keys of the layout, at the octave the keyboard starts in:
// the C sharp and the D sharp of the octave above middle C.
const DIGIT_2 = 73;
const SEMICOLON = 75;

test("a key let go under Shift lets go of its note", async ({ page }) => {
  await openKeyboard(page);

  // `;` comes up as `:`, a name egui has -- but not the name it went down as.
  await page.keyboard.down("Semicolon");
  await expect.poll(() => held(page)).toEqual([SEMICOLON]);
  await page.keyboard.down("Shift");
  await page.keyboard.up("Semicolon");
  await expect.poll(() => held(page)).toEqual([]);
  await page.keyboard.up("Shift");

  // `2` comes up as `@`, a name egui has no key for at all.
  await page.keyboard.down("Digit2");
  await expect.poll(() => held(page)).toEqual([DIGIT_2]);
  await page.keyboard.down("Shift");
  await page.keyboard.up("Digit2");
  await expect.poll(() => held(page)).toEqual([]);
  await page.keyboard.up("Shift");

  // Neither is left for dead: each plays again, and is let go again.
  for (const [key, note] of [
    ["Semicolon", SEMICOLON],
    ["Digit2", DIGIT_2],
  ]) {
    await page.keyboard.down(key);
    await expect.poll(() => held(page)).toEqual([note]);
    await page.keyboard.up(key);
    await expect.poll(() => held(page)).toEqual([]);
  }
});

test("a key is its place with Shift already down", async ({ page }) => {
  await openKeyboard(page);

  // Shift is held to turn a knob finely; the keys go on being the keys.
  await page.keyboard.down("Shift");
  await page.keyboard.down("Digit2");
  await expect.poll(() => held(page)).toEqual([DIGIT_2]);
  await page.keyboard.down("Semicolon");
  await expect.poll(() => held(page)).toEqual([DIGIT_2, SEMICOLON]);
  // Shift comes up first: the keys come up under their plain names.
  await page.keyboard.up("Shift");
  await page.keyboard.up("Digit2");
  await expect.poll(() => held(page)).toEqual([SEMICOLON]);
  await page.keyboard.up("Semicolon");
  await expect.poll(() => held(page)).toEqual([]);
});
