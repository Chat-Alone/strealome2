export async function isLiveionReachable(url: string, secret?: string): Promise<boolean> {
  const baseUrl = url.replace(/\/+$/, '');
  const headers: Record<string, string> = {};
  if (secret) {
    headers.Authorization = `Bearer ${secret}`;
  }

  try {
    const resp = await fetch(`${baseUrl}/api/streams/`, {
      method: 'GET',
      headers,
      signal: AbortSignal.timeout(2_000),
    });
    return resp.ok;
  } catch {
    return false;
  }
}

export async function ensureLiveionOrSkip(testInfo: {
  skip: (cond?: boolean, desc?: string) => void;
}): Promise<{ url: string; secret: string }> {
  const url = (process.env.E2E_LIVEION_URL || 'http://127.0.0.1:7777').replace(/\/+$/, '');
  const secret = process.env.E2E_LIVEION_SECRET ?? 'ci-liveion-secret';
  const reachable = await isLiveionReachable(url, secret);

  if (!reachable) {
    if (process.env.E2E_REQUIRE_LIVEION === '1') {
      throw new Error(`liveion SFU is required (E2E_REQUIRE_LIVEION=1) but unreachable at ${url}`);
    }
    testInfo.skip(true, `liveion SFU is unreachable at ${url}; skipping SFU test`);
  }

  return { url, secret };
}
