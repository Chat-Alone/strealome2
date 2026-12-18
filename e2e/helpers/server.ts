import { spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export interface StrealomeServerHandle {
  baseUrl: string;
  port: number;
  logFile: string;
  stop(): Promise<void>;
}

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const e2eDir = path.resolve(__dirname, '..');
const repoRoot = path.resolve(e2eDir, '..');

async function allocateFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (!address || typeof address === 'string') {
        server.close(() => reject(new Error('Failed to allocate a free TCP port')));
        return;
      }
      const { port } = address;
      server.close((err) => {
        if (err) reject(err);
        else resolve(port);
      });
    });
  });
}

function waitForExit(child: ChildProcess, timeoutMs: number): Promise<boolean> {
  if (child.exitCode !== null || child.signalCode !== null) {
    return Promise.resolve(true);
  }
  return new Promise((resolve) => {
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        child.off('exit', onExit);
        resolve(false);
      }
    }, timeoutMs);
    const onExit = () => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        resolve(true);
      }
    };
    child.once('exit', onExit);
  });
}

export async function startStrealomeServer(opts?: {
  liveionUrl?: string;
  liveionSecret?: string;
  roomReleaseSecs?: number;
}): Promise<StrealomeServerHandle> {
  const binPath =
    process.env.E2E_STREALOME_BIN || path.resolve(repoRoot, 'target/debug/strealome');
  if (!fs.existsSync(binPath)) {
    throw new Error(
      `strealome binary not found at ${binPath}. Run "cargo build --bin strealome" or set E2E_STREALOME_BIN.`,
    );
  }

  const port = await allocateFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'strealome-e2e-'));
  const dbPath = path.join(tmpDir, 'sqlite.db');

  const resultsDir = path.join(e2eDir, 'test-results');
  fs.mkdirSync(resultsDir, { recursive: true });
  const logFile = path.join(resultsDir, 'strealome.log');
  const logStream = fs.createWriteStream(logFile, { flags: 'a' });
  logStream.write(`\n=== Starting strealome on 127.0.0.1:${port} ===\n`);

  const liveionUrl = opts?.liveionUrl ?? process.env.E2E_LIVEION_URL ?? 'http://127.0.0.1:7777';
  const liveionSecret =
    opts?.liveionSecret ?? process.env.E2E_LIVEION_SECRET ?? 'ci-liveion-secret';
  const roomReleaseSecs = opts?.roomReleaseSecs ?? 15;

  const args = [
    '--bind',
    `127.0.0.1:${port}`,
    '--jwt-secret',
    'e2e-test-secret-key',
    '--db-path',
    dbPath,
    '--stun-urls',
    '',
    '--room-release-secs',
    String(roomReleaseSecs),
    '--liveion-url',
    liveionUrl,
    '--liveion-secret',
    liveionSecret,
  ];

  // strealome resolves `frontend/` relative to its current working directory.
  const child = spawn(binPath, args, {
    cwd: repoRoot,
    env: process.env,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let spawnFailed = false;
  let earlyExitError: Error | null = null;
  child.once('error', (err) => {
    spawnFailed = true;
    earlyExitError = new Error(`Failed to spawn strealome (${binPath}): ${err.message}`);
  });

  const recentLogs: string[] = [];
  const appendLog = (chunk: Buffer, prefix: string) => {
    const text = chunk.toString('utf8');
    logStream.write(text);
    for (const line of text.split(/\r?\n/)) {
      if (!line) continue;
      recentLogs.push(`${prefix}${line}`);
      if (recentLogs.length > 40) {
        recentLogs.shift();
      }
    }
  };

  child.stdout?.on('data', (chunk: Buffer) => appendLog(chunk, ''));
  child.stderr?.on('data', (chunk: Buffer) => appendLog(chunk, '[stderr] '));

  const onEarlyExit = (code: number | null, signal: NodeJS.Signals | null) => {
    earlyExitError = new Error(
      `strealome exited prematurely (code=${code}, signal=${signal}). Logs:\n${recentLogs.join('\n')}`,
    );
  };
  child.once('exit', onEarlyExit);

  let stopPromise: Promise<void> | null = null;
  const stop = async (): Promise<void> => {
    if (stopPromise) return stopPromise;
    stopPromise = (async () => {
      child.off('exit', onEarlyExit);
      if (
        !spawnFailed &&
        child.pid !== undefined &&
        child.exitCode === null &&
        child.signalCode === null
      ) {
        child.kill('SIGTERM');
        const exitedGracefully = await waitForExit(child, 3_000);
        if (
          !spawnFailed &&
          !exitedGracefully &&
          child.exitCode === null &&
          child.signalCode === null
        ) {
          child.kill('SIGKILL');
          await waitForExit(child, 2_000);
        }
      }
      await new Promise<void>((resolve) => {
        if (logStream.closed || logStream.destroyed) {
          resolve();
          return;
        }
        logStream.end(() => resolve());
      });
      fs.rmSync(tmpDir, { recursive: true, force: true });
    })();
    return stopPromise;
  };

  try {
    const deadline = Date.now() + 15_000;
    let ready = false;
    while (Date.now() < deadline) {
      if (earlyExitError) {
        throw earlyExitError;
      }
      try {
        const resp = await fetch(`${baseUrl}/login`, {
          method: 'GET',
          signal: AbortSignal.timeout(1_000),
        });
        if (resp.status === 200) {
          ready = true;
          break;
        }
      } catch {
        // Server still binding/starting up; retry after short delay.
      }
      await new Promise((resolve) => setTimeout(resolve, 100));
    }

    if (!ready) {
      if (earlyExitError) {
        throw earlyExitError;
      }
      throw new Error(
        `Timed out waiting for ${baseUrl}/login to return 200. Logs:\n${recentLogs.join('\n')}`,
      );
    }

    child.off('exit', onEarlyExit);
    return { baseUrl, port, logFile, stop };
  } catch (err) {
    await stop();
    throw err;
  }
}
