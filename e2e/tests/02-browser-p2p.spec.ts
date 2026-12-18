import type { Page } from '@playwright/test';
import { expect, test } from '../helpers/fixtures.ts';
import { installFakeScreenShare, waitForVideoPlaying } from '../helpers/media.ts';

function findRoomCard(page: Page, roomId: string) {
  return page
    .locator('#rooms-grid > div')
    .filter({ has: page.locator(`button.join-room-card-btn[data-room-id="${roomId}"]`) });
}

async function waitForLiveMicTrack(page: Page) {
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

test('camera preview cleanup, screen P2P live, live controls, and stop broadcast', async ({
  server,
  createClient,
}) => {
  const alice = await createClient('alice');
  const bob = await createClient('bob');

  const createResp = await alice.context.request.post(`${server.baseUrl}/room/create`, {
    data: { name: 'Browser P2P Room' },
  });
  expect(createResp.ok()).toBe(true);
  const createJson = (await createResp.json()) as {
    success?: boolean;
    payload?: { room?: { share_link?: string } };
  };
  const roomId = createJson.payload?.room?.share_link ?? '';
  expect(roomId.length).toBeGreaterThan(0);

  const aliceWhipRequests: string[] = [];
  const aliceWhepRequests: string[] = [];
  alice.page.on('request', (req) => {
    const url = req.url();
    if (url.includes('/rtc/whip/')) {
      aliceWhipRequests.push(`${req.method()} ${url}`);
    } else if (url.includes('/rtc/whep/')) {
      aliceWhepRequests.push(`${req.method()} ${url}`);
    }
  });

  // Record every getUserMedia track created on Alice's page to verify clean release on modal close.
  await alice.page.addInitScript(() => {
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

  await installFakeScreenShare(alice.page);

  await alice.page.goto(`/share/${encodeURIComponent(roomId)}`, {
    waitUntil: 'domcontentloaded',
  });
  await expect(alice.page.locator('#loadingContainer')).toBeHidden();
  await expect(alice.page.locator('#broadcastBtn')).toBeVisible();

  const extraPages: Page[] = [];
  try {
    await test.step('Camera preview plays frames without WHIP/WHEP and releases all tracks on close', async () => {
      await alice.page.locator('#broadcastBtn').click();
      await expect(alice.page.locator('#broadcastModal')).toBeVisible();

      // Wait for BroadcastPanel.open() initial device enumeration and mic preview to finish
      // before switching source so open() cannot start an overlapping camera preview.
      await waitForLiveMicTrack(alice.page);

      await alice.page.locator('[data-source="camera"]').click();

      const camPreview = await waitForVideoPlaying(alice.page, '#previewVideo');
      expect(camPreview.width).toBeGreaterThan(0);
      expect(camPreview.height).toBeGreaterThan(0);

      expect(aliceWhipRequests).toEqual([]);
      expect(aliceWhepRequests).toEqual([]);

      const previewLiveTracks = await alice.page.evaluate(() => {
        const video = document.querySelector('#previewVideo') as HTMLVideoElement | null;
        const stream = video?.srcObject;
        if (!(stream instanceof MediaStream)) return 0;
        const tracks = stream.getTracks();
        (
          window as unknown as { __capturedCamTracks?: MediaStreamTrack[] }
        ).__capturedCamTracks = tracks;
        return tracks.filter((t) => t.kind === 'video' && t.readyState === 'live').length;
      });
      expect(previewLiveTracks).toBeGreaterThan(0);

      await alice.page.locator('#closeBroadcastModal').click();

      await expect
        .poll(async () => {
          return alice.page.evaluate(() => {
            const modalHidden =
              document.getElementById('broadcastModal')?.classList.contains('hidden') ?? false;
            const video = document.querySelector('#previewVideo') as HTMLVideoElement | null;
            const camTracks =
              (window as unknown as { __capturedCamTracks?: MediaStreamTrack[] })
                .__capturedCamTracks ?? [];
            const gumTracks =
              (window as unknown as { __trackedGumTracks?: MediaStreamTrack[] })
                .__trackedGumTracks ?? [];
            return {
              modalHidden,
              srcObjectIsNull: video?.srcObject === null,
              camEnded:
                camTracks.length > 0 && camTracks.every((t) => t.readyState === 'ended'),
              gumEnded:
                gumTracks.length > 0 && gumTracks.every((t) => t.readyState === 'ended'),
            };
          });
        })
        .toEqual({
          modalHidden: true,
          srcObjectIsNull: true,
          camEnded: true,
          gumEnded: true,
        });
    });

    await test.step('Screen preview, frame-snap cover upload, and Auto P2P broadcast start', async () => {
      await alice.page.locator('#broadcastBtn').click();
      await expect(alice.page.locator('#broadcastModal')).toBeVisible();

      // Step 1 persisted source='camera'; wait for BroadcastPanel.open() to finish starting
      // camera + mic previews before switching to screen so late camera resolution cannot clobber it.
      await waitForVideoPlaying(alice.page, '#previewVideo');
      await waitForLiveMicTrack(alice.page);

      await alice.page.locator('[data-source="screen"]').click();
      await expect
        .poll(async () => {
          return alice.page.evaluate(() => {
            const video = document.querySelector('#previewVideo') as HTMLVideoElement | null;
            return video?.srcObject === null;
          });
        })
        .toBe(true);
      await expect(alice.page.locator('#pickScreenPreviewBtn')).toBeVisible();
      await alice.page.locator('#pickScreenPreviewBtn').click();

      const screenPreview = await waitForVideoPlaying(alice.page, '#previewVideo');
      expect(screenPreview.width).toBeGreaterThan(0);
      expect(screenPreview.height).toBeGreaterThan(0);

      const [coverPutResp] = await Promise.all([
        alice.page.waitForResponse(
          (resp) =>
            resp.url().includes(`/room/${encodeURIComponent(roomId)}/cover`) &&
            resp.request().method() === 'PUT',
        ),
        alice.page.locator('#captureCoverBtn').click(),
      ]);
      expect(coverPutResp.status()).toBe(200);
      await expect(alice.page.locator('#coverPreviewImg')).toBeVisible();

      const coverGetResp = await alice.context.request.get(
        `${server.baseUrl}/room/${encodeURIComponent(roomId)}/cover`,
      );
      expect(coverGetResp.status()).toBe(200);
      expect(coverGetResp.headers()['x-content-type-options']).toBe('nosniff');

      const advDetails = alice.page.locator('#advancedSettingsDetails');
      const isOpen = await advDetails.evaluate((el) => (el as HTMLDetailsElement).open);
      if (!isOpen) {
        await advDetails.locator('summary').click();
      }
      await expect(alice.page.locator('#transportAutoBtn')).toHaveClass(/transport-pill-active/);
      await expect(alice.page.locator('#p2pLimitSlider')).toHaveValue('3');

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
    });

    await test.step('Bob receives P2P stream while Alice plays muted local preview with zero WHEP', async () => {
      const aliceHostPreview = await waitForVideoPlaying(alice.page, '#streamVideo');
      expect(aliceHostPreview.width).toBeGreaterThan(0);
      expect(aliceHostPreview.height).toBeGreaterThan(0);

      const aliceVideoState = await alice.page.evaluate(() => {
        const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
        return {
          muted: video?.muted ?? false,
          hasStream: video?.srcObject instanceof MediaStream,
        };
      });
      expect(aliceVideoState).toEqual({ muted: true, hasStream: true });
      expect(aliceWhipRequests).toEqual([]);
      expect(aliceWhepRequests).toEqual([]);

      await bob.page.goto(`/share/${encodeURIComponent(roomId)}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(bob.page.locator('#loadingContainer')).toBeHidden();

      await expect(bob.page.locator('#liveStatusCapsule')).toBeVisible();
      await expect(bob.page.locator('#liveCapsuleMode')).toHaveText('P2P');
      await expect(bob.page.locator('#liveStatusCapsule')).toContainText('P2P');

      const bobPlayback = await waitForVideoPlaying(bob.page, '#streamVideo');
      expect(bobPlayback.width).toBeGreaterThan(0);
      expect(bobPlayback.height).toBeGreaterThan(0);
      await expect(bob.page.locator('#offlineOverlay')).toBeHidden();

      // Open `/` in a second tab on Alice's context so her active broadcast session stays live.
      const homePage = await alice.context.newPage();
      extraPages.push(homePage);
      await homePage.goto('/', { waitUntil: 'domcontentloaded' });
      const card = findRoomCard(homePage, roomId);
      await expect(card).toBeVisible();
      await expect(card).toContainText('直播中');
    });

    await test.step('Live controls (switch source, mic mute toggle, bitrate slider) keep Bob playing', async () => {
      await expect(alice.page.locator('#hostLiveBar')).toBeVisible();

      const prevVideoTrackId = await alice.page.evaluate(() => {
        const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
        const stream = video?.srcObject;
        return stream instanceof MediaStream ? (stream.getVideoTracks()[0]?.id ?? null) : null;
      });
      expect(prevVideoTrackId).toBeTruthy();

      await alice.page.locator('#liveSwitchSourceBtn').click();
      await expect
        .poll(async () => {
          return alice.page.evaluate((oldId) => {
            const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
            const stream = video?.srcObject;
            const track = stream instanceof MediaStream ? stream.getVideoTracks()[0] : null;
            return Boolean(track && track.id !== oldId && track.readyState === 'live');
          }, prevVideoTrackId);
        })
        .toBe(true);

      await waitForVideoPlaying(alice.page, '#streamVideo');

      await alice.page.locator('#liveMicMuteBtn').click();
      await expect(alice.page.locator('#liveMicMuteBtn')).toContainText('取消静音');
      await alice.page.locator('#liveMicMuteBtn').click();
      await expect(alice.page.locator('#liveMicMuteBtn')).toContainText('麦克风静音');

      const bitrateSlider = alice.page.locator('#liveBitrateSlider');
      await bitrateSlider.fill('6000');
      await bitrateSlider.dispatchEvent('change');
      await expect(alice.page.locator('#liveBitrateValue')).toHaveText('6.0 Mbps');

      const bobAfterControls = await waitForVideoPlaying(bob.page, '#streamVideo');
      expect(bobAfterControls.width).toBeGreaterThan(0);
      expect(bobAfterControls.height).toBeGreaterThan(0);
      await expect(bob.page.locator('#liveStatusCapsule')).toContainText('P2P');

      expect(alice.getPageErrors()).toEqual([]);
      expect(bob.getPageErrors()).toEqual([]);
    });

    await test.step('Stop broadcast returns Alice and Bob to offline overlay and `/` to 未开播', async () => {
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

      const homePage = extraPages[0];
      if (homePage) {
        await homePage.reload({ waitUntil: 'domcontentloaded' });
        const card = findRoomCard(homePage, roomId);
        await expect(card).toBeVisible();
        await expect(card).toContainText('未开播');
      }
    });

    expect(aliceWhipRequests).toEqual([]);
    expect(aliceWhepRequests).toEqual([]);
    expect(alice.getPageErrors()).toEqual([]);
    expect(bob.getPageErrors()).toEqual([]);
  } finally {
    for (const p of extraPages) {
      await p.close().catch(() => {});
    }
  }
});
