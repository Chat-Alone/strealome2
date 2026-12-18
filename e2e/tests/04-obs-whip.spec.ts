import type { Page, Response } from '@playwright/test';
import { expect, test as baseE2eTest } from '../helpers/fixtures.ts';
import { ensureLiveionOrSkip } from '../helpers/liveion.ts';
import {
  type ObsWhipSession,
  startSimulatedObsWhip,
  waitForVideoPlaying,
} from '../helpers/media.ts';
import { type StrealomeServerHandle, startStrealomeServer } from '../helpers/server.ts';

const test = baseE2eTest.extend<{}, { server: StrealomeServerHandle }>({
  server: [
    async ({}, use) => {
      const handle = await startStrealomeServer({ roomReleaseSecs: 3 });
      try {
        await use(handle);
      } finally {
        await handle.stop();
      }
    },
    { scope: 'worker' },
  ],
});

test.beforeAll(async () => {
  await ensureLiveionOrSkip(test);
});

test('OBS WHIP ingest, host opt-in muted preview, tab-close host retention, and token reset teardown', async ({
  browser,
  server,
  createClient,
}) => {
  test.setTimeout(75_000);

  const alice = await createClient('alice');
  const bob = await createClient('bob');

  const createResp = await alice.context.request.post(`${server.baseUrl}/room/create`, {
    data: { name: 'OBS WHIP Room' },
  });
  expect(createResp.ok()).toBe(true);
  const createJson = (await createResp.json()) as {
    success?: boolean;
    payload?: { room?: { share_link?: string } };
  };
  const roomId = createJson.payload?.room?.share_link ?? '';
  expect(roomId.length).toBeGreaterThan(0);

  const encodedRoom = encodeURIComponent(roomId);

  const aliceWhepRequests: string[] = [];
  alice.page.on('request', (req) => {
    if (req.url().includes('/rtc/whep/') && req.method() === 'POST') {
      aliceWhepRequests.push(`${req.method()} ${req.url()}`);
    }
  });

  const obsContext = await browser.newContext({ baseURL: server.baseUrl });
  const obsPage = await obsContext.newPage();
  const cleanupState: {
    obsSession: ObsWhipSession | null;
    aliceRejoinPage: Page | null;
  } = {
    obsSession: null,
    aliceRejoinPage: null,
  };

  try {
    let whipUrl = '';
    let bearerToken = '';

    await test.step('Alice joins room and reads WHIP URL & Bearer Token from OBS WHIP tab', async () => {
      await alice.page.goto(`/share/${encodedRoom}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(alice.page.locator('#loadingContainer')).toBeHidden();
      await expect(alice.page.locator('#broadcastBtn')).toBeVisible();

      await alice.page.locator('#broadcastBtn').click();
      await expect(alice.page.locator('#broadcastModal')).toBeVisible();

      const [obsCredsResp] = await Promise.all([
        alice.page.waitForResponse(
          (resp) =>
            resp.url().includes(`/room/${encodedRoom}/obs-credentials`) &&
            resp.request().method() === 'GET',
        ),
        alice.page.locator('#tabObsWhip').click(),
      ]);
      expect(obsCredsResp.status()).toBe(200);
      await expect(alice.page.locator('#obsWhipPanel')).toBeVisible();

      await expect(alice.page.locator('#obsWhipUrlBlock')).toHaveAttribute('data-copy', /\/rtc\/whip\//);
      await expect(alice.page.locator('#obsTokenBlock')).toHaveAttribute('data-copy', /\S+/);

      whipUrl = (await alice.page.locator('#obsWhipUrlBlock').getAttribute('data-copy')) ?? '';
      bearerToken = (await alice.page.locator('#obsTokenBlock').getAttribute('data-copy')) ?? '';
      expect(whipUrl).toContain(`/rtc/whip/${roomId}`);
      expect(bearerToken.length).toBeGreaterThan(10);

      await alice.page.locator('#closeBroadcastModal').click();
      await expect(alice.page.locator('#broadcastModal')).toBeHidden();
    });

    await test.step('Simulated OBS WHIP client publishes to live777 (201 Created & ICE connected)', async () => {
      let whipPostStatus: number | null = null;
      const onObsResponse = (resp: Response) => {
        if (resp.url().includes(`/rtc/whip/${encodedRoom}`) && resp.request().method() === 'POST') {
          whipPostStatus = resp.status();
        }
      };
      obsPage.on('response', onObsResponse);
      try {
        cleanupState.obsSession = await startSimulatedObsWhip(obsPage, { whipUrl, bearerToken });
      } finally {
        obsPage.off('response', onObsResponse);
      }
      expect(whipPostStatus).toBe(201);
      expect(cleanupState.obsSession.location).toContain('/rtc/session/');
    });

    await test.step('Bob joins room and plays live OBS video via WHEP (201)', async () => {
      const bobWhepPromise = bob.page.waitForResponse(
        (resp) =>
          resp.url().includes(`/rtc/whep/${encodedRoom}`) && resp.request().method() === 'POST',
        { timeout: 25_000 },
      );

      await bob.page.goto(`/share/${encodedRoom}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(bob.page.locator('#loadingContainer')).toBeHidden();

      const bobWhepResp = await bobWhepPromise;
      expect(bobWhepResp.status()).toBe(201);

      await expect(bob.page.locator('#liveStatusCapsule')).toBeVisible();
      await expect(bob.page.locator('#liveCapsuleMode')).toHaveText('SFU (OBS)');

      const bobPlayback = await waitForVideoPlaying(bob.page, '#streamVideo');
      expect(bobPlayback.width).toBeGreaterThan(0);
      expect(bobPlayback.height).toBeGreaterThan(0);
      await expect(bob.page.locator('#offlineOverlay')).toBeHidden();
    });

    await test.step('Alice sees #obsStageCard with zero auto WHEP and toggles opt-in muted preview', async () => {
      await expect(alice.page.locator('#obsStageCard')).toBeVisible();
      await expect(alice.page.locator('#obsStageHint')).toBeVisible();
      await expect(alice.page.locator('#liveCapsuleMode')).toHaveText('SFU (OBS)');
      expect(aliceWhepRequests).toEqual([]);

      const [previewWhepResp] = await Promise.all([
        alice.page.waitForResponse(
          (resp) =>
            resp.url().includes(`/rtc/whep/${encodedRoom}`) && resp.request().method() === 'POST',
          { timeout: 25_000 },
        ),
        alice.page.locator('#obsPreviewToggleBtn').click(),
      ]);
      expect(previewWhepResp.status()).toBe(201);

      const alicePreview = await waitForVideoPlaying(alice.page, '#streamVideo');
      expect(alicePreview.width).toBeGreaterThan(0);
      expect(alicePreview.height).toBeGreaterThan(0);

      const isMuted = await alice.page.evaluate(() => {
        const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
        return video?.muted ?? false;
      });
      expect(isMuted).toBe(true);
      await expect(alice.page.locator('#obsPreviewToggleBtn')).toContainText('关闭静音预览');
      await expect(alice.page.locator('#obsPreviewToggleBtn')).toBeEnabled();

      const [previewDeleteResp] = await Promise.all([
        alice.page.waitForResponse(
          (resp) =>
            resp.url().includes('/rtc/session/') && resp.request().method() === 'DELETE',
        ),
        alice.page.locator('#obsPreviewToggleBtn').click(),
      ]);
      expect(previewDeleteResp.ok()).toBe(true);

      await expect(alice.page.locator('#obsStageCard')).toBeVisible();
      await expect(alice.page.locator('#obsStageHint')).toBeVisible();
      await expect(alice.page.locator('#obsPreviewToggleBtn')).toContainText('拉流预览（静音）');
      await expect
        .poll(() =>
          alice.page.evaluate(() => {
            const video = document.querySelector('#streamVideo') as HTMLVideoElement | null;
            return video?.srcObject === null;
          }),
        )
        .toBe(true);
    });

    await test.step('Alice closes tab (> --room-release-secs 3) while Bob stays live and Alice keeps host_id', async () => {
      await expect(bob.page.locator('#viewerCount')).toHaveText('2');
      await alice.page.close();
      await expect(bob.page.locator('#viewerCount')).toHaveText('1');

      await bob.page.waitForTimeout(4_500);

      const bobStillPlaying = await waitForVideoPlaying(bob.page, '#streamVideo');
      expect(bobStillPlaying.width).toBeGreaterThan(0);
      expect(bobStillPlaying.height).toBeGreaterThan(0);
      await expect(bob.page.locator('#offlineOverlay')).toBeHidden();

      const detailResult = await bob.page.evaluate(async (id) => {
        const resp = await fetch(`/room/detail?room=${encodeURIComponent(id)}`, {
          method: 'GET',
          credentials: 'same-origin',
        });
        const json = (await resp.json()) as {
          success?: boolean;
          payload?: { host_id?: number; is_live?: boolean; hosting?: boolean };
        };
        return { status: resp.status, json };
      }, roomId);

      expect(detailResult.status).toBe(200);
      expect(detailResult.json.success).toBe(true);
      expect(detailResult.json.payload?.host_id).toBe(alice.userId);
      expect(detailResult.json.payload?.is_live).toBe(true);
      expect(detailResult.json.payload?.hosting).toBe(false);
    });

    await test.step('Alice rejoins, resets OBS token -> Bob goes offline and old token returns 401/403', async () => {
      const aliceRejoinPage = await alice.context.newPage();
      cleanupState.aliceRejoinPage = aliceRejoinPage;
      await aliceRejoinPage.goto(`/share/${encodedRoom}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(aliceRejoinPage.locator('#loadingContainer')).toBeHidden();

      await expect(aliceRejoinPage.locator('#broadcastBtn')).toBeVisible();
      await expect(aliceRejoinPage.locator('#stopLiveHeaderBtn')).toBeVisible();
      await expect(aliceRejoinPage.locator('#obsStageCard')).toBeVisible();
      await expect(aliceRejoinPage.locator('#obsForceStopBtn')).toBeVisible();

      await aliceRejoinPage.locator('#broadcastBtn').click();
      await expect(aliceRejoinPage.locator('#broadcastModal')).toBeVisible();
      await aliceRejoinPage.locator('#tabObsWhip').click();
      await expect(aliceRejoinPage.locator('#obsWhipPanel')).toBeVisible();
      await expect(aliceRejoinPage.locator('#obsStreamStatusBadge')).toContainText('正在推流中');
      await expect(aliceRejoinPage.locator('#obsTokenBlock')).toHaveAttribute('data-copy', /\S+/);

      const [resetResp] = await Promise.all([
        aliceRejoinPage.waitForResponse(
          (resp) =>
            resp.url().includes(`/room/${encodedRoom}/obs-credentials/reset`) &&
            resp.request().method() === 'POST',
        ),
        aliceRejoinPage.locator('#resetObsTokenBtn').click(),
      ]);
      expect(resetResp.status()).toBe(200);

      const resetJson = (await resetResp.json()) as {
        success?: boolean;
        payload?: { bearer_token?: string };
      };
      expect(resetJson.success).toBe(true);
      const newBearerToken = resetJson.payload?.bearer_token ?? '';
      expect(newBearerToken.length).toBeGreaterThan(10);
      expect(newBearerToken).not.toBe(bearerToken);
      await expect(aliceRejoinPage.locator('#obsTokenBlock')).toHaveAttribute(
        'data-copy',
        newBearerToken,
      );

      await expect(bob.page.locator('#offlineOverlay')).toBeVisible();
      await expect(bob.page.locator('#liveStatusCapsule')).toBeHidden();
      await expect(aliceRejoinPage.locator('#obsStreamStatusBadge')).toContainText('未推流');

      const oldWhipResp = await obsContext.request.post(whipUrl, {
        headers: {
          'Content-Type': 'application/sdp',
          Authorization: `Bearer ${bearerToken}`,
        },
        data: 'v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n',
      });
      expect([401, 403]).toContain(oldWhipResp.status());
    });

    expect(alice.getPageErrors()).toEqual([]);
    expect(bob.getPageErrors()).toEqual([]);
  } finally {
    if (cleanupState.obsSession) {
      await cleanupState.obsSession.stop().catch(() => {});
    }
    if (cleanupState.aliceRejoinPage) {
      await cleanupState.aliceRejoinPage.close().catch(() => {});
    }
    await obsContext.close().catch(() => {});
  }
});
