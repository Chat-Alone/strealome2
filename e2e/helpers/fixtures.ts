import { test as baseTest, type BrowserContext, type Page } from '@playwright/test';
import { startStrealomeServer, type StrealomeServerHandle } from './server.ts';

export interface AuthedClient {
  username: string;
  password: string;
  userId: number;
  context: BrowserContext;
  page: Page;
  getPageErrors(): string[];
}

interface TestFixtures {
  createClient: (label: string) => Promise<AuthedClient>;
}

interface WorkerFixtures {
  server: StrealomeServerHandle;
}

let clientCounter = 0;

function buildUniqueUsername(label: string): string {
  clientCounter += 1;
  const cleanLabel = label.replace(/[^a-zA-Z0-9_]/g, '').slice(0, 10) || 'user';
  const timePart = Date.now().toString(36).slice(-4);
  const randPart = Math.random().toString(36).slice(2, 4);
  const raw = `${cleanLabel}_${timePart}${randPart}${clientCounter}`;
  return raw.length < 4 ? raw.padEnd(4, '0') : raw.slice(0, 24);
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

export const test = baseTest.extend<TestFixtures, WorkerFixtures>({
  server: [
    async ({}, use) => {
      const handle = await startStrealomeServer();
      try {
        await use(handle);
      } finally {
        await handle.stop();
      }
    },
    { scope: 'worker' },
  ],

  createClient: async ({ browser, server }, use, testInfo) => {
    const clients: Array<{ context: BrowserContext; errors: string[] }> = [];

    const createClient = async (label: string): Promise<AuthedClient> => {
      const username = buildUniqueUsername(label);
      const password = 'Pass12345';

      const context = await browser.newContext({
        baseURL: server.baseUrl,
        permissions: ['camera', 'microphone'],
      });
      const errors: string[] = [];
      const attachErrorListener = (targetPage: Page) => {
        targetPage.on('pageerror', (err) => {
          errors.push(`[${label}] ${err.stack || err.message || String(err)}`);
        });
      };
      context.on('page', attachErrorListener);
      clients.push({ context, errors });

      const regResp = await context.request.post(`${server.baseUrl}/user/register`, {
        data: { username, password },
      });
      if (!regResp.ok()) {
        const body = await regResp.text().catch(() => '');
        throw new Error(`Register failed (${regResp.status()}): ${body}`);
      }
      const regJson = (await regResp.json()) as {
        success?: boolean;
        payload?: { id?: number };
        error?: string;
      };
      if (!regJson.success || typeof regJson.payload?.id !== 'number') {
        throw new Error(`Unexpected register response: ${JSON.stringify(regJson)}`);
      }

      const loginResp = await context.request.post(`${server.baseUrl}/user/login`, {
        data: { username, password, remember: false },
      });
      if (!loginResp.ok()) {
        const body = await loginResp.text().catch(() => '');
        throw new Error(`Login failed (${loginResp.status()}): ${body}`);
      }
      const loginJson = (await loginResp.json()) as {
        success?: boolean;
        error?: string;
      };
      if (!loginJson.success) {
        throw new Error(`Unexpected login response: ${JSON.stringify(loginJson)}`);
      }

      const cookies = await context.cookies(server.baseUrl);
      const tokenCookie = cookies.find((c) => c.name === 'token');
      if (!tokenCookie) {
        throw new Error('Login did not populate HttpOnly token cookie on BrowserContext');
      }
      const userId = decodeJwtSub(tokenCookie.value) ?? regJson.payload.id;

      const page = await context.newPage();
      return {
        username,
        password,
        userId,
        context,
        page,
        getPageErrors: () => [...errors],
      };
    };

    try {
      await use(createClient);
    } finally {
      for (const client of clients) {
        await client.context.close().catch(() => {});
      }
    }

    const allPageErrors = clients.flatMap((c) => c.errors);
    if (allPageErrors.length > 0) {
      if (testInfo.errors.length > 0) {
        await testInfo.attach('pageerrors', {
          body: allPageErrors.join('\n'),
          contentType: 'text/plain',
        });
      } else {
        throw new Error(`Uncaught pageerror(s) during test:\n${allPageErrors.join('\n')}`);
      }
    }
  },
});

export { expect } from '@playwright/test';
