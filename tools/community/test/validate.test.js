// node --test tools/community/test
import { test } from "node:test";
import assert from "node:assert/strict";
import { validateConfig, normalizeSwitches, familyOf, switchLine, checkText, blockedTerms } from "../src/validate.js";

const base = { name: "1080p Balanced", hardware: { chip: "Apple M5 Pro", ramGB: 24, macos: "27.2" },
  switches: { WINMAC_OUTPUT: "1920x1080", RAYS: "1" } };

test("families follow the Apple GPU families", () => {
  assert.equal(familyOf("M1"), 7);
  assert.equal(familyOf("M2 Max"), 8);
  assert.equal(familyOf("M3 Pro"), 9);
  assert.equal(familyOf("M4"), 9);
  assert.equal(familyOf("M5 Pro"), 10);
  assert.equal(familyOf("Intel"), null);
});

test("a normal config is normalized", () => {
  const c = validateConfig(base);
  assert.equal(c.chip, "M5 Pro");
  assert.equal(c.family, 10);
  assert.deepEqual(Object.keys(c.switches), ["RAYS", "WINMAC_OUTPUT"]);
  assert.equal(switchLine(c.switches), "RAYS='1' WINMAC_OUTPUT='1920x1080'");
});

test("any-Mac configs have no chip", () => {
  const c = validateConfig({ ...base, hardware: { ramGB: 16 } });
  assert.equal(c.chip, null);
  assert.equal(c.family, null);
});

test("paths and machine-only switches are dropped", () => {
  const { switches, dropped } = normalizeSwitches({ RAYS: "1", WINMAC_GAME_DIR: "Z:", WINMAC_SHADERS_DIR: "x", RAYS_PLUS: "1" });
  assert.deepEqual(switches, { RAYS: "1" });
  assert.deepEqual(dropped.sort(), ["RAYS_PLUS", "WINMAC_GAME_DIR", "WINMAC_SHADERS_DIR"]);
});

test("values that are unsafe in a shell are refused", () => {
  for (const v of ["$(rm -rf ~)", "a b", "x'y", "`id`", "a;b", "a\"b", "a\\b"]) {
    assert.throws(() => normalizeSwitches({ WINMAC_OUTPUT: v }), /not allowed/, v);
  }
  assert.throws(() => normalizeSwitches({ "PATH": "1" }), /unknown switch/);
  assert.throws(() => normalizeSwitches({ "winmac_x": "1" }), /unknown switch/);
});

test("links, hashes and build numbers are refused anywhere", () => {
  assert.throws(() => validateConfig({ ...base, note: "see https://example.org" }), /links/);
  assert.throws(() => validateConfig({ ...base, note: "from example.com" }), /links/);
  assert.throws(() => validateConfig({ ...base, note: "exe " + "ab".repeat(16) }), /hashes/);
  assert.throws(() => validateConfig({ ...base, name: "for 2.0.1234.5" }), /build numbers/);
  assert.doesNotThrow(() => validateConfig({ ...base, note: "FSR 4 at 58% and 0.5 draw scale on macOS 27.2" }));
});

test("blocked words come from the secret", () => {
  const terms = blockedTerms(" Foo ,bar,, ");
  assert.deepEqual(terms, ["foo", "bar"]);
  assert.throws(() => checkText("works like FOO does", terms), /other projects/);
  assert.throws(() => validateConfig({ ...base, author: "barman" }, terms), /other projects/);
});

test("fields are bounded", () => {
  assert.throws(() => validateConfig({ ...base, name: "ab" }), /name/);
  assert.throws(() => validateConfig({ ...base, hardware: { chip: "M9 Turbo" } }), /chip/);
  assert.throws(() => validateConfig({ ...base, hardware: { ramGB: 4 } }), /memory/);
  assert.throws(() => validateConfig({ ...base, fps: 999 }), /fps/);
  assert.throws(() => validateConfig({ ...base, switches: {} }), /at least one/);
  assert.equal(validateConfig({ ...base, note: "two\nlines\u0000" }).note, "two lines");
});
