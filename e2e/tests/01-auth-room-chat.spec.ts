import type { Page } from '@playwright/test';
import { expect, test } from '../helpers/fixtures.ts';
import { MINIMAL_PNG_BUFFER } from '../helpers/media.ts';

function buildUniqueUsername(prefix: string): string {
  const clean = prefix.replace(/[^a-zA-Z0-9_]/g, '').slice(0, 6) || 'user';
  const timePart = Date.now().toString(36).slice(-4);
  const randPart = Math.random().toString(36).slice(2, 5);
  const candidate = `${clean}_${timePart}${randPart}`;
  return candidate.slice(0, 16);
}

function decodeJwtSub(token: string): number | null {
  const parts = token.split('.');
  if (parts.length < 2) return null;
  try {
    const payload = JSON.parse(Buffer.from(parts[1], 'base64url').toString('utf8')) as {
      sub?: unknown;
    };
    return typeof payload.sub === 'number' ? payload.sub : null;
  } catch {
    return null;
  }
}

function findRoomCard(page: Page, roomId: string) {
  return page
    .locator('#rooms-grid > div')
    .filter({ has: page.locator(`button.join-room-card-btn[data-room-id="${roomId}"]`) });
}

test('auth UI, room lifecycle, chat, cover CRUD, permission boundaries, and host transfer', async ({
  browser,
  server,
  createClient,
}) => {
  const aliceUsername = buildUniqueUsername('alice');
  const alicePassword = 'Pass12345';

  const aliceContext = await browser.newContext({
    baseURL: server.baseUrl,
    permissions: ['camera', 'microphone'],
  });
  const alicePageErrors: string[] = [];
  aliceContext.on('page', (targetPage) => {
    targetPage.on('pageerror', (err) => {
      alicePageErrors.push(`[alice] ${err.stack || err.message || String(err)}`);
    });
  });

  try {
    const alicePage = await aliceContext.newPage();
    let roomId = '';
    let aliceUserId: number | null = null;
    const initialTitle = 'Alice Live Room';
    const updatedTitle = 'Alice Updated Live Title';

    await test.step('Alice registers and logs in via UI, creates room, and verifies home card', async () => {
      await alicePage.goto('/register', { waitUntil: 'domcontentloaded' });
      await expect(alicePage.locator('#registerForm')).toBeVisible();

      await alicePage.locator('#registerForm #username').fill(aliceUsername);
      await alicePage.locator('#registerForm #password').fill(alicePassword);
      await alicePage.locator('#registerForm #confirmPassword').fill(alicePassword);
      await alicePage.locator('#registerBtn').click();

      await expect(alicePage.locator('#successToast')).toBeVisible();
      await alicePage.waitForURL(/\/login/, { waitUntil: 'domcontentloaded', timeout: 15_000 });

      await expect(alicePage.locator('#loginForm')).toBeVisible();
      await alicePage.locator('#loginForm #username').fill(aliceUsername);
      await alicePage.locator('#loginForm #password').fill(alicePassword);
      await alicePage.locator('#loginBtn').click();

      await alicePage.waitForURL((url) => url.pathname === '/', {
        waitUntil: 'domcontentloaded',
        timeout: 15_000,
      });
      await expect(alicePage.locator('#current-user-display')).toContainText(aliceUsername);

      const cookies = await aliceContext.cookies(server.baseUrl);
      const tokenCookie = cookies.find((c) => c.name === 'token');
      expect(tokenCookie).toBeDefined();
      aliceUserId = tokenCookie ? decodeJwtSub(tokenCookie.value) : null;
      expect(typeof aliceUserId).toBe('number');

      await alicePage.locator('#create-room-btn').click();
      await expect(alicePage.locator('#create-room-modal')).toBeVisible();
      await alicePage.locator('#room-name-input').fill(initialTitle);
      await alicePage.locator('#confirm-create-room').click();

      await alicePage.waitForURL(/\/share\/[^/]+/, {
        waitUntil: 'domcontentloaded',
        timeout: 15_000,
      });

      const rawRoomSegment = new URL(alicePage.url()).pathname.split('/share/')[1] ?? '';
      roomId = decodeURIComponent(rawRoomSegment);
      expect(roomId.length).toBeGreaterThan(0);

      await expect(alicePage.locator('#loadingContainer')).toBeHidden();
      await expect(alicePage.locator('#roomName')).toHaveText(initialTitle);
      await expect(alicePage.locator('#broadcastBtn')).toBeVisible();
      await expect(alicePage.locator('#viewerCount')).toHaveText('1');

      await alicePage.goto('/', { waitUntil: 'domcontentloaded' });
      const card = findRoomCard(alicePage, roomId);
      await expect(card).toBeVisible();
      await expect(card).toContainText(initialTitle);
      await expect(card).toContainText('未开播');

      const enterBtn = card.locator('button.join-room-card-btn');
      await expect(enterBtn).toHaveText('进入房间');
      await enterBtn.click();

      await alicePage.waitForURL(/\/share\/[^/]+/, {
        waitUntil: 'domcontentloaded',
        timeout: 15_000,
      });
      await expect(alicePage.locator('#loadingContainer')).toBeHidden();
      await expect(alicePage.locator('#broadcastBtn')).toBeVisible();
      await expect(alicePage.locator('#viewerCount')).toHaveText('1');
    });

    const bob = await createClient('bob');

    await test.step('Bob joins room, viewerCount updates to 2, chat & viewersList sync', async () => {
      await bob.page.goto(`/share/${encodeURIComponent(roomId)}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(bob.page.locator('#loadingContainer')).toBeHidden();

      await expect(alicePage.locator('#viewerCount')).toHaveText('2');
      await expect(bob.page.locator('#viewerCount')).toHaveText('2');

      const aliceMessage = 'Hello from Alice!';
      await alicePage.locator('#messageInput').fill(aliceMessage);
      await alicePage.locator('#sendMessageBtn').click();

      await expect(alicePage.locator('#chatContainer')).toContainText(aliceMessage);
      await expect(bob.page.locator('#chatContainer')).toContainText(aliceMessage);

      const bobMessage = 'Hi Alice, Bob is here!';
      await bob.page.locator('#messageInput').fill(bobMessage);
      await bob.page.locator('#sendMessageBtn').click();

      await expect(bob.page.locator('#chatContainer')).toContainText(bobMessage);
      await expect(alicePage.locator('#chatContainer')).toContainText(bobMessage);

      await alicePage.locator('#viewersTab').click();
      await expect(alicePage.locator('#viewersList')).toContainText(aliceUsername);
      await expect(alicePage.locator('#viewersList')).toContainText(bob.username);

      await bob.page.locator('#viewersTab').click();
      await expect(bob.page.locator('#viewersList')).toContainText(aliceUsername);
      await expect(bob.page.locator('#viewersList')).toContainText(bob.username);

      await alicePage.locator('#chatTab').click();
      await bob.page.locator('#chatTab').click();
    });

    await test.step('Alice updates live title from broadcast panel and Bob sees real-time update', async () => {
      await alicePage.locator('#broadcastBtn').click();
      await expect(alicePage.locator('#broadcastModal')).toBeVisible();

      await alicePage.locator('#broadcastTitleInput').fill(updatedTitle);
      await alicePage.locator('#saveBroadcastTitleBtn').click();

      await expect(alicePage.locator('#roomName')).toHaveText(updatedTitle);
      await expect(bob.page.locator('#roomName')).toHaveText(updatedTitle);
      await expect(bob.page.locator('#chatContainer')).toContainText(updatedTitle);
    });

    await test.step('Alice uploads PNG cover, verifies GET /cover and home card, then clears cover', async () => {
      const [uiUploadResp] = await Promise.all([
        alicePage.waitForResponse(
          (resp) =>
            resp.url().includes(`/room/${encodeURIComponent(roomId)}/cover`) &&
            resp.request().method() === 'PUT',
        ),
        alicePage.locator('#coverFileInput').setInputFiles({
          name: 'cover.png',
          mimeType: 'image/png',
          buffer: MINIMAL_PNG_BUFFER,
        }),
      ]);
      expect(uiUploadResp.status()).toBe(200);
      await expect(alicePage.locator('#coverPreviewImg')).toBeVisible();

      // Also exercise raw PNG upload so magic-byte sniffing stores exact image/png
      // (the UI file input re-encodes uploads through canvas compression as WebP/JPEG).
      const rawPutStatus = await alicePage.evaluate(
        async ({ id, pngBytes }) => {
          const resp = await fetch(`/room/${encodeURIComponent(id)}/cover`, {
            method: 'PUT',
            credentials: 'same-origin',
            headers: { 'Content-Type': 'image/png' },
            body: new Uint8Array(pngBytes),
          });
          return resp.status;
        },
        { id: roomId, pngBytes: Array.from(MINIMAL_PNG_BUFFER) },
      );
      expect(rawPutStatus).toBe(200);

      const getCoverResp = await aliceContext.request.get(
        `${server.baseUrl}/room/${encodeURIComponent(roomId)}/cover`,
      );
      expect(getCoverResp.status()).toBe(200);
      expect(getCoverResp.headers()['content-type']).toBe('image/png');
      expect(getCoverResp.headers()['x-content-type-options']).toBe('nosniff');
      expect((await getCoverResp.body()).equals(MINIMAL_PNG_BUFFER)).toBe(true);

      // Keep Alice's room WebSocket open in alicePage while checking `/` in a second tab
      // so disconnecting does not trigger automatic host reassignment to Bob.
      const homePage = await aliceContext.newPage();
      try {
        await homePage.goto('/', { waitUntil: 'domcontentloaded' });
        const card = findRoomCard(homePage, roomId);
        await expect(card).toBeVisible();
        await expect(card).toContainText(updatedTitle);

        const cardCoverImg = card.locator(`img[src*="/room/${roomId}/cover"]`);
        await expect(cardCoverImg).toBeVisible();
        await expect
          .poll(() =>
            cardCoverImg.evaluate((el) => {
              const img = el as HTMLImageElement;
              return img.complete && img.naturalWidth > 0;
            }),
          )
          .toBe(true);
      } finally {
        await homePage.close().catch(() => {});
      }

      const [clearResp] = await Promise.all([
        alicePage.waitForResponse(
          (resp) =>
            resp.url().includes(`/room/${encodeURIComponent(roomId)}/cover`) &&
            resp.request().method() === 'DELETE',
        ),
        alicePage.locator('#clearCoverBtn').click(),
      ]);
      expect(clearResp.status()).toBe(200);
      await expect(alicePage.locator('#coverPreviewImg')).toBeHidden();
      await expect(alicePage.locator('#coverPreviewPlaceholder')).toBeVisible();

      const deletedCoverResp = await aliceContext.request.get(
        `${server.baseUrl}/room/${encodeURIComponent(roomId)}/cover`,
      );
      expect(deletedCoverResp.status()).toBe(404);

      await alicePage.locator('#closeBroadcastModal').click();
      await expect(alicePage.locator('#broadcastModal')).toBeHidden();
    });

    await test.step('Permission boundaries deny viewer UI controls and host API calls with 403', async () => {
      await expect(bob.page.locator('#broadcastBtn')).toBeHidden();
      await expect(bob.page.locator('#offlineStartLiveBtn')).toBeHidden();

      await bob.page.locator('#viewersTab').click();
      await expect(bob.page.locator('#viewersList .transfer-ownership-btn')).toHaveCount(0);
      await bob.page.locator('#chatTab').click();

      const statuses = await bob.page.evaluate(
        async ({ id, targetId, pngBytes }) => {
          const transferResp = await fetch('/room/transfer', {
            method: 'POST',
            credentials: 'same-origin',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ room: id, target_id: targetId }),
          });
          const coverResp = await fetch(`/room/${encodeURIComponent(id)}/cover`, {
            method: 'PUT',
            credentials: 'same-origin',
            headers: { 'Content-Type': 'image/png' },
            body: new Uint8Array(pngBytes),
          });
          const obsResp = await fetch(`/room/${encodeURIComponent(id)}/obs-credentials`, {
            method: 'GET',
            credentials: 'same-origin',
          });
          return {
            transfer: transferResp.status,
            cover: coverResp.status,
            obs: obsResp.status,
          };
        },
        { id: roomId, targetId: bob.userId, pngBytes: Array.from(MINIMAL_PNG_BUFFER) },
      );

      expect(statuses).toEqual({
        transfer: 403,
        cover: 403,
        obs: 403,
      });
    });

    await test.step('Alice transfers ownership to Bob via #viewersList and UI roles swap', async () => {
      await alicePage.locator('#viewersTab').click();
      const transferBtn = alicePage.locator(
        `#viewersList .transfer-ownership-btn[data-userid="${bob.userId}"]`,
      );
      await expect(transferBtn).toBeVisible();
      await transferBtn.click();

      await alicePage.locator('#chatTab').click();
      await expect(alicePage.locator('#chatContainer')).toContainText(
        `${aliceUsername} 已将直播间所有权转移给 ${bob.username}。`,
      );

      await expect(bob.page.locator('#broadcastBtn')).toBeVisible();
      await expect(bob.page.locator('#offlineStartLiveBtn')).toBeVisible();
      await expect(alicePage.locator('#broadcastBtn')).toBeHidden();
      await expect(alicePage.locator('#offlineStartLiveBtn')).toBeHidden();
    });

    expect(bob.getPageErrors()).toEqual([]);
  } finally {
    await aliceContext.close().catch(() => {});
  }

  expect(alicePageErrors).toEqual([]);
});
