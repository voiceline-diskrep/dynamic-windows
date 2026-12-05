'use strict';

const { test } = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..');
const settingsHtml = fs.readFileSync(path.join(ROOT, 'src/renderer/settings.html'), 'utf8');
const islandHtml = fs.readFileSync(path.join(ROOT, 'src/renderer/island.html'), 'utf8');
const canvasJs = fs.readFileSync(path.join(ROOT, 'src/renderer/canvas-engine.js'), 'utf8');
const configRs = fs.readFileSync(path.join(ROOT, 'src-rust/src/config.rs'), 'utf8');
const mcpJs = fs.readFileSync(path.join(ROOT, 'src/mcp/dynamic-windows-mcp.js'), 'utf8');

test('Settings UI: has persistent top-right Get Pro button, Pro modal, and clean About page', () => {
  assert.ok(settingsHtml.includes('id="btn-topbar-get-pro"'), 'Missing top-right Get Pro button');
  assert.ok(settingsHtml.includes('id="btn-about-go-pro"'), 'Missing About Go Pro button');
  assert.ok(settingsHtml.includes('id="pro-modal-backdrop"'), 'Missing Pro modal');
  assert.ok(settingsHtml.includes('id="about-app-title"'), 'Missing dynamic About title');
  assert.ok(settingsHtml.includes("isPro ? 'Dynamic Windows Pro' : 'Dynamic Windows'"), 'About title must switch to Dynamic Windows Pro');
  assert.strictEqual(settingsHtml.includes('Native Rust &bull; WebView2'), false, 'About must not display Native Rust WebView2');
  assert.strictEqual(settingsHtml.includes('Native Rust • WebView2'), false, 'About JS must not append Native Rust WebView2');
  assert.strictEqual(settingsHtml.includes('Dynamic Island for Windows by Antigravity'), false, 'About must not display Dynamic Island for Windows by Antigravity');
});

test('Settings UI: locks Claude Code, Codex, Home Layout editor, and Word-by-Word lyrics for Free users', () => {
  assert.ok(settingsHtml.includes('id="lock-ai-claude"'), 'Claude Code should have Pro lock');
  assert.ok(settingsHtml.includes('id="lock-ai-codex"'), 'Codex should have Pro lock');
  assert.ok(settingsHtml.includes('id="setting-ai-antigravity"'), 'Antigravity should remain unlocked');
  assert.ok(settingsHtml.includes('id="home-layout-pro-banner"'), 'Home Layout editor should have Pro lock banner');
  assert.ok(settingsHtml.includes('id="lock-dynamicLyrics"'), 'Word-by-word lyrics should have Pro lock');
  assert.ok(settingsHtml.includes('id="setting-crowbrainEnabled"'), 'CrowBrain local context connector toggle should exist');
  assert.ok(settingsHtml.includes('id="btn-crowbrain-save"'), 'CrowBrain manual context snapshot button should exist');
});

test('Onboarding UI: explains Claude Code & Codex require Pro while Antigravity is Free', () => {
  assert.ok(islandHtml.includes('data-ai="claude" data-pro-only="true"'), 'Claude Code onboarding card should be Pro-gated');
  assert.ok(islandHtml.includes('data-ai="codex" data-pro-only="true"'), 'Codex onboarding card should be Pro-gated');
  assert.ok(islandHtml.includes('id="ob-get-pro-btn"'), 'Onboarding should include Get Pro option');
  assert.ok(islandHtml.includes('Continue Free'), 'Onboarding should clearly allow continuing free');
});

test('Canvas Engine: gates Drop Shelf Keep zone, Word lyrics toggle, and adds Clock sub-tab animations + icons', () => {
  assert.ok(canvasJs.includes('let dynamicLyricsEnabled = false;'), 'Word-by-word lyrics must default to false');
  assert.ok(canvasJs.includes('Keep on Shelf · PRO'), 'Drop Shelf right zone must show Pro lock for Free users');
  assert.ok(canvasJs.includes("icon: 'clock'") && canvasJs.includes("icon: 'stopwatch'") && canvasJs.includes("icon: 'book'") && canvasJs.includes("icon: 'bed_alarm'"), 'Clock sub-tabs must use clock, stopwatch, book, and bedside alarm icons');
  assert.ok(canvasJs.includes('function switchClockSubMode('), 'Clock sub-tabs must use animated switcher');
  assert.ok(canvasJs.includes("id === 'alarm_inc_h'") && canvasJs.includes("id === 'alarm_dec_h'"), 'Alarm arrow click IDs must be handled');
});

test('Rust config defaults and MCP bridge client headers match Free/Pro architecture', () => {
  assert.ok(configRs.includes('"dynamicLyrics": false'), 'Rust config must default dynamicLyrics to false');
  assert.ok(configRs.includes('"liveLyrics": true'), 'Rust config must keep liveLyrics true for Free');
  assert.ok(configRs.includes('"aiProviders": ["antigravity"]'), 'Rust config must default aiProviders to antigravity only');
  assert.ok(configRs.includes('"crowbrainEnabled": false'), 'Rust config must include CrowBrain settings');
  assert.ok(mcpJs.includes("'X-DW-Client-Name'") && mcpJs.includes("'X-DW-Client-Env'"), 'MCP bridge must forward client attestation headers');
});
