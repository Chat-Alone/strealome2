import type { Page } from '@playwright/test';
import { expect, test } from '../helpers/fixtures.ts';
import { ensureLiveionOrSkip } from '../helpers/liveion.ts';
import { installFakeScreenShare, waitForVideoPlaying } from '../helpers/media.ts';

async function installMicTracker(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const md = navigator.mediaDevices;
    if (!md || typeof md.getUserMedia !== 'function') return;
    const origGetUserMedia = md.getUserMedia.bind(md);
    const tracked: MediaStreamTrack[] = [];
    (window as unknown as { __trackedGumTracks?: MediaStreamTrack[] }).__trackedGumTracks = tracked;
    md.getUserMedia = async (constraints?: MediaStreamConstraints) => {
      const stream = await origGetUserMedia(constraints);
      for (const track of stream.getTracks()) {
        tracked.push(track);
      }
      return stream;
    };
  });
}

async function waitForLiveMicTrack(page: Page): Promise<void> {
  await expect
    .poll(async () => {
      return page.evaluate(() => {
        const gumTracks =
          (window as unknown as { __trackedGumTracks?: MediaStreamTrack[] }).__trackedGumTracks ??
          [];
        return gumTracks.some((t) => t.kind === 'audio' && t.readyState === 'live');
      });
    })
    .toBe(true);
}

async function getStageVideoTrackId(page: Page): Promise<string | null> {
  return page.evaluate(() => {
    const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
    const stream = video?.srcObject;
    return stream instanceof MediaStream ? (stream.getVideoTracks()[0]?.id ?? null) : null;
  });
}

async function waitForStageVideoTrackChange(page: Page, prevTrackId: string | null): Promise<string> {
  let nextId: string | null = null;
  await expect
    .poll(async () => {
      const current = await page.evaluate((oldId) => {
        const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
        const stream = video?.srcObject;
        const track = stream instanceof MediaStream ? stream.getVideoTracks()[0] : null;
        if (!track || track.readyState !== 'live' || track.id === oldId) {
          return null;
        }
        return track.id;
      }, prevTrackId);
      nextId = current;
      return current;
    }, { timeout: 25_000 })
    .not.toBeNull();

  if (!nextId) {
    throw new Error(`Stage #streamVideo track did not change from ${prevTrackId}`);
  }
  return nextId;
}

test.beforeAll(async () => {
  await ensureLiveionOrSkip(test);
});

test('Mode A P2P -> live777 SFU Make-Before-Break cutover -> 15s hysteresis P2P recovery', async ({
  server,
  createClient,
}) => {
  test.setTimeout(90_000);

  const alice = await createClient('alice');
  const bob = await createClient('bob');
  const charlie = await createClient('charlie');

  const createResp = await alice.context.request.post(`${server.baseUrl}/room/create`, {
    data: { name: 'Hybrid SFU Room' },
  });
  expect(createResp.ok()).toBe(true);
  const createJson = (await createResp.json()) as {
    success?: boolean;
    payload?: { room?: { share_link?: string } };
  };
  const roomId = createJson.payload?.room?.share_link ?? '';
  expect(roomId.length).toBeGreaterThan(0);

  await installMicTracker(alice.page);
  await installFakeScreenShare(alice.page);

  await alice.page.goto(`/share/${encodeURIComponent(roomId)}`, {
    waitUntil: 'domcontentloaded',
  });
  await expect(alice.page.locator('#loadingContainer')).toBeHidden();
  await expect(alice.page.locator('#broadcastBtn')).toBeVisible();

  await test.step('Alice sets Auto mode P2P viewer threshold to 1 and starts screen broadcast', async () => {
    await alice.page.locator('#broadcastBtn').click();
    await expect(alice.page.locator('#broadcastModal')).toBeVisible();

    // Wait for BroadcastPanel.open() device enumeration and mic preview to finish before starting.
    await waitForLiveMicTrack(alice.page);

    await expect(alice.page.locator('#pickScreenPreviewBtn')).toBeVisible();
    await alice.page.locator('#pickScreenPreviewBtn').click();
    const preview = await waitForVideoPlaying(alice.page, '#previewVideo');
    expect(preview.width).toBeGreaterThan(0);
    expect(preview.height).toBeGreaterThan(0);

    const advDetails = alice.page.locator('#advancedSettingsDetails');
    const isOpen = await advDetails.evaluate((el) => (el as HTMLDetailsElement).open);
    if (!isOpen) {
      await advDetails.locator('summary').click();
    }
    await expect(alice.page.locator('#transportAutoBtn')).toHaveClass(/transport-pill-active/);
    await alice.page.locator('#p2pLimitSlider').fill('1');
    await expect(alice.page.locator('#p2pLimitValue')).toHaveText('1 人');

    const [startResp] = await Promise.all([
      alice.page.waitForResponse(
        (resp) =>
          resp.url().includes(`/room/${encodeURIComponent(roomId)}/stream/start`) &&
          resp.request().method() === 'POST',
      ),
      alice.page.locator('#startBroadcastBtn').click(),
    ]);
    expect(startResp.status()).toBe(200);

    await expect(alice.page.locator('#broadcastModal')).toBeHidden();
    await expect(alice.page.locator('#stopLiveHeaderBtn')).toBeVisible();
    await expect(alice.page.locator('#localPreviewTag')).toBeVisible();
    await expect(alice.page.locator('#offlineOverlay')).toBeHidden();
    await expect(alice.page.locator('#liveStatusCapsule')).toBeVisible();
    await expect(alice.page.locator('#liveCapsuleMode')).toHaveText('P2P');
  });

  let bobP2pTrackId: string | null = null;

  await test.step('Bob (viewer #1) joins and watches over P2P with live video frames', async () => {
    await bob.page.goto(`/share/${encodeURIComponent(roomId)}`, {
      waitUntil: 'domcontentloaded',
    });
    await expect(bob.page.locator('#loadingContainer')).toBeHidden();

    await expect(alice.page.locator('#viewerCount')).toHaveText('2');
    await expect(bob.page.locator('#liveStatusCapsule')).toBeVisible();
    await expect(bob.page.locator('#liveCapsuleMode')).toHaveText('P2P');
    await expect(bob.page.locator('#liveStatusCapsule')).toContainText('P2P');

    const bobPlayback = await waitForVideoPlaying(bob.page, '#streamVideo');
    expect(bobPlayback.width).toBeGreaterThan(0);
    expect(bobPlayback.height).toBeGreaterThan(0);
    await expect(bob.page.locator('#offlineOverlay')).toBeHidden();

    bobP2pTrackId = await getStageVideoTrackId(bob.page);
    expect(bobP2pTrackId).toBeTruthy();
  });

  let bobSfuTrackId: string | null = null;

  await test.step('Charlie (viewer #2) triggers cutover to live777 SFU (WHIP/WHEP 201 + live video)', async () => {
    const encodedRoom = encodeURIComponent(roomId);
    const aliceWhipPromise = alice.page.waitForResponse(
      (resp) =>
        resp.url().includes(`/rtc/whip/${encodedRoom}`) && resp.request().method() === 'POST',
      { timeout: 25_000 },
    );
    const bobWhepPromise = bob.page.waitForResponse(
      (resp) =>
        resp.url().includes(`/rtc/whep/${encodedRoom}`) && resp.request().method() === 'POST',
      { timeout: 25_000 },
    );
    const charlieWhepPromise = charlie.page.waitForResponse(
      (resp) =>
        resp.url().includes(`/rtc/whep/${encodedRoom}`) && resp.request().method() === 'POST',
      { timeout: 25_000 },
    );

    await charlie.page.goto(`/share/${encodedRoom}`, {
      waitUntil: 'domcontentloaded',
    });
    await expect(charlie.page.locator('#loadingContainer')).toBeHidden();

    const [aliceWhipResp, bobWhepResp, charlieWhepResp] = await Promise.all([
      aliceWhipPromise,
      bobWhepPromise,
      charlieWhepPromise,
    ]);
    expect(aliceWhipResp.status()).toBe(201);
    expect(bobWhepResp.status()).toBe(201);
    expect(charlieWhepResp.status()).toBe(201);

    await expect(alice.page.locator('#liveCapsuleMode')).toHaveText('SFU', { timeout: 20_000 });
    await expect(alice.page.locator('#liveStatusCapsule')).toContainText('SFU');
    await expect(bob.page.locator('#liveCapsuleMode')).toHaveText('SFU', { timeout: 20_000 });
    await expect(bob.page.locator('#liveStatusCapsule')).toContainText('SFU');
    await expect(charlie.page.locator('#liveCapsuleMode')).toHaveText('SFU', { timeout: 20_000 });
    await expect(charlie.page.locator('#liveStatusCapsule')).toContainText('SFU');

    bobSfuTrackId = await waitForStageVideoTrackChange(bob.page, bobP2pTrackId);

    const [bobSfuPlayback, charlieSfuPlayback] = await Promise.all([
      waitForVideoPlaying(bob.page, '#streamVideo'),
      waitForVideoPlaying(charlie.page, '#streamVideo'),
    ]);
    expect(bobSfuPlayback.width).toBeGreaterThan(0);
    expect(bobSfuPlayback.height).toBeGreaterThan(0);
    expect(charlieSfuPlayback.width).toBeGreaterThan(0);
    expect(charlieSfuPlayback.height).toBeGreaterThan(0);
  });

  await test.step('Charlie leaves and stream recovers back to P2P after 15s hysteresis window', async () => {
    await charlie.page.close();
    await expect(alice.page.locator('#viewerCount')).toHaveText('2');

    await expect(alice.page.locator('#liveCapsuleMode')).toHaveText('P2P', { timeout: 30_000 });
    await expect(alice.page.locator('#liveStatusCapsule')).toContainText('P2P');
    await expect(bob.page.locator('#liveCapsuleMode')).toHaveText('P2P', { timeout: 30_000 });
    await expect(bob.page.locator('#liveStatusCapsule')).toContainText('P2P');

    await waitForStageVideoTrackChange(bob.page, bobSfuTrackId);

    const bobRecoveredPlayback = await waitForVideoPlaying(bob.page, '#streamVideo');
    expect(bobRecoveredPlayback.width).toBeGreaterThan(0);
    expect(bobRecoveredPlayback.height).toBeGreaterThan(0);
  });

  await test.step('Alice stops broadcast and both Alice and Bob transition to offline state', async () => {
    const [stopResp] = await Promise.all([
      alice.page.waitForResponse(
        (resp) =>
          resp.url().includes(`/room/${encodeURIComponent(roomId)}/stream/stop`) &&
          resp.request().method() === 'POST',
      ),
      alice.page.locator('#stopLiveHeaderBtn').click(),
    ]);
    expect(stopResp.status()).toBe(200);

    await expect(alice.page.locator('#offlineOverlay')).toBeVisible();
    await expect(bob.page.locator('#offlineOverlay')).toBeVisible();
    await expect(alice.page.locator('#stopLiveHeaderBtn')).toBeHidden();
  });

  expect(alice.getPageErrors()).toEqual([]);
  expect(bob.getPageErrors()).toEqual([]);
  expect(charlie.getPageErrors()).toEqual([]);
});
