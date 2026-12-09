import { describe, expect, it } from 'vitest';
import {
  buildLayoutResource,
  buildResource,
  buildScriptResource,
  buildStyleResource,
  decodeKv3,
  encodeKv3,
  readResourceBlocks,
} from '../tools/lib/kv3.mjs';
import { parseVpkBuffer, readVpkFile, vpkWrite } from '../tools/lib/vpk.mjs';
import {
  HOST_PANEL_NAME,
  buildConfigScriptSource,
  buildSynclockPanorama,
  patchHostLayoutScripts,
  synclockDrawerLayoutAst,
} from '../tools/build.mjs';
import { fallbackPortraitSvg } from '../tools/preview/vtex.mjs';

describe('Source 2 KV3 resource and VPK v2 compiler', () => {
  it('compiles .vxml_c, .vcss_c, .vjs_c and packs VPK v2 with ArchiveMD5SectionSize=0 and PreloadBytes=0', () => {
    const layoutBuf = buildLayoutResource('synclock_drawer', synclockDrawerLayoutAst());
    const layoutRes = readResourceBlocks(layoutBuf);
    expect(layoutRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA', 'LaCo']);
    const decoded = decodeKv3(layoutRes.blocks[2].data);
    expect(decoded.m_AST.m_pRoot.eType).toBe('ROOT');

    const styleBuf = buildStyleResource('synclock_drawer', Buffer.from('#SynclockDrawer { width: 500px; }'));
    const styleRes = readResourceBlocks(styleBuf);
    expect(styleRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA']);

    const scriptSrc = buildConfigScriptSource({
      bridgeUrl: 'https://synclock.example/bridge.html',
      port: 47821,
      token: 'abc',
    });
    const scriptBuf = buildScriptResource('synclock_config', Buffer.from(scriptSrc));
    const scriptRes = readResourceBlocks(scriptBuf);
    expect(scriptRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA']);
    expect(scriptRes.blocks[1].data.toString('utf8')).toBe(scriptSrc);

    const vpkBuf = vpkWrite({
      'panorama/layout/synclock_drawer.vxml_c': layoutBuf,
      'panorama/styles/synclock_drawer.vcss_c': styleBuf,
      'panorama/scripts/synclock_config.vjs_c': scriptBuf,
    });

    // Verify VPK v2 header invariants required by Source 2 / Synclock
    expect(vpkBuf.readUInt32LE(0)).toBe(0x55aa1234);
    expect(vpkBuf.readUInt32LE(4)).toBe(2);
    expect(vpkBuf.readUInt32LE(16)).toBe(0); // ArchiveMD5SectionSize = 0

    const parsed = parseVpkBuffer(vpkBuf, 'test_dir.vpk');
    expect(parsed.entries.size).toBe(3);
    for (const entry of parsed.entries.values()) {
      expect(entry.preload.length).toBe(0);
      expect(entry.archiveIndex).toBe(0x7fff);
    }
    expect(readVpkFile(parsed, 'panorama/scripts/synclock_config.vjs_c')).toEqual(scriptBuf);
  });

  it('patches a host layout with SCRIPTS includes while preserving its top panel and styles', () => {
    const fakeStockHost = buildLayoutResource('hud_personal_best', {
      eType: 'ROOT',
      vecChildren: [
        {
          eType: 'STYLES',
          vecChildren: [
            {
              eType: 'INCLUDE',
              child: { eType: 'REFERENCE_COMPILED', name: 'panorama/styles/citadel_base_styles.vcss' },
            },
          ],
        },
        {
          eType: 'PANEL',
          name: HOST_PANEL_NAME,
          vecChildren: [],
        },
      ],
    });

    const patched = patchHostLayoutScripts(fakeStockHost, HOST_PANEL_NAME, [
      'synclock_config',
      'synclock',
    ]);
    const blocks = readResourceBlocks(patched).blocks;
    const laco = blocks.find((b: { type: string }) => b.type === 'LaCo');
    expect(laco).toBeDefined();
    if (!laco) throw new Error('missing LaCo block');
    const ast = decodeKv3(laco.data).m_AST.m_pRoot;
    const scriptsNode = ast.vecChildren.find((c: { eType: string }) => c.eType === 'SCRIPTS');
    expect(scriptsNode.vecChildren.map((i: { child: { name: string } }) => i.child.name)).toEqual([
      'panorama/scripts/synclock_config.vjs',
      'panorama/scripts/synclock.vjs',
    ]);

    // Idempotency: patching an already-patched layout must NOT duplicate SCRIPTS entries.
    const patchedTwice = patchHostLayoutScripts(patched, HOST_PANEL_NAME, [
      'synclock_config',
      'synclock',
    ]);
    const laco2 = readResourceBlocks(patchedTwice).blocks.find(
      (b: { type: string }) => b.type === 'LaCo',
    );
    expect(laco2).toBeDefined();
    if (!laco2) throw new Error('missing LaCo block');
    const scriptsNode2 = decodeKv3(laco2.data).m_AST.m_pRoot.vecChildren.find(
      (c: { eType: string }) => c.eType === 'SCRIPTS',
    );
    expect(scriptsNode2.vecChildren.map((i: { child: { name: string } }) => i.child.name)).toEqual([
      'panorama/scripts/synclock_config.vjs',
      'panorama/scripts/synclock.vjs',
    ]);

    // Preserves non-default resourceVersion from stock resource header.
    const origBlocks = readResourceBlocks(fakeStockHost).blocks.map(
      (b: { type: string; data: Buffer }) => [b.type, b.data],
    );
    const version7Host = buildResource(7, origBlocks);
    const patchedV7 = patchHostLayoutScripts(version7Host, HOST_PANEL_NAME, [
      'synclock_config',
      'synclock',
    ]);
    expect(readResourceBlocks(patchedV7).resourceVersion).toBe(7);
  });

  it('round-trips KV3 f64/i64/u64 values, XML-escapes fallback SVG initials, and validates build --port', async () => {
    // Odd and even l4 counts verify 8-byte alignment before L8 in KV3 v5 buf2.
    const payloadOdd = {
      pi: ['f64', Math.PI],
      neg: ['i64', -9007199254740993n],
      big: ['u64', 18446744073709551615n],
      tag: 'odd',
    };
    const decodedOdd = decodeKv3(encodeKv3(payloadOdd));
    expect(decodedOdd).toEqual(payloadOdd);

    const payloadEven = {
      pi: ['f64', -0.125],
      neg: ['i64', 42n],
      big: ['u64', 99n],
      tag1: 'a',
      tag2: 'b',
    };
    const decodedEven = decodeKv3(encodeKv3(payloadEven));
    expect(decodedEven).toEqual(payloadEven);

    // Fallback SVG XML-escapes ampersands (e.g., "Mo & Krill" -> "M&amp;").
    const svg = fallbackPortraitSvg('Mo & Krill', 'krill');
    expect(svg).toContain('>M&amp;</text>');
    expect(svg).not.toContain('>M&</text>');

    // buildSynclockPanorama rejects invalid port numbers.
    await expect(
      buildSynclockPanorama({ noGame: true, port: Number.NaN }),
    ).rejects.toThrow(/Invalid --port/);
    await expect(
      buildSynclockPanorama({ noGame: true, port: 80 }),
    ).rejects.toThrow(/Invalid --port/);
    await expect(
      buildSynclockPanorama({ noGame: true, port: 70000 }),
    ).rejects.toThrow(/Invalid --port/);
  });
});
