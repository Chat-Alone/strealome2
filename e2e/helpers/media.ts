import type { Page } from '@playwright/test';

export const MINIMAL_PNG_BUFFER: Buffer = Buffer.from(
  '89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c63f8cfc0f01f00050001ff89993d1d0000000049454e44ae426082',
  'hex',
);

export async function installFakeScreenShare(page: Page): Promise<void> {
  await page.addInitScript(() => {
    let invocationCount = 0;
    const palette = ['#2563eb', '#16a34a', '#dc2626', '#9333ea', '#ea580c', '#0891b2'];

    if (!navigator.mediaDevices) {
      Object.defineProperty(navigator, 'mediaDevices', {
        value: {},
        configurable: true,
        writable: true,
      });
    }

    navigator.mediaDevices.getDisplayMedia = async (
      constraints?: DisplayMediaStreamOptions,
    ): Promise<MediaStream> => {
      invocationCount += 1;
      const shareIndex = invocationCount;
      const bg = palette[(shareIndex - 1) % palette.length];

      const canvas = document.createElement('canvas');
      canvas.width = 640;
      canvas.height = 360;
      const ctx = canvas.getContext('2d');
      let frame = 0;

      const drawFrame = () => {
        if (!ctx) return;
        frame += 1;
        ctx.fillStyle = bg;
        ctx.fillRect(0, 0, canvas.width, canvas.height);

        const x = (frame * 12) % (canvas.width - 80);
        ctx.fillStyle = '#ffffff';
        ctx.fillRect(x, 40, 80, 50);

        ctx.fillStyle = '#f8fafc';
        ctx.font = 'bold 32px monospace';
        ctx.fillText(`SHARE #${shareIndex} FRAME ${frame}`, 32, 200);
      };

      drawFrame();
      const timerId = window.setInterval(drawFrame, 50);

      const canvasStream = canvas.captureStream(20);
      const tracks: MediaStreamTrack[] = [...canvasStream.getVideoTracks()];

      let audioCtx: AudioContext | null = null;
      let osc: OscillatorNode | null = null;
      let gain: GainNode | null = null;
      const wantAudio = constraints?.audio !== false;
      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;

      if (wantAudio && AudioCtx) {
        audioCtx = new AudioCtx();
        if (audioCtx.state === 'suspended') {
          audioCtx.resume().catch(() => {});
        }
        osc = audioCtx.createOscillator();
        osc.type = 'sine';
        osc.frequency.value = 220 + ((shareIndex - 1) % 6) * 110;
        gain = audioCtx.createGain();
        gain.gain.value = 0.02;
        const dest = audioCtx.createMediaStreamDestination();
        osc.connect(gain);
        gain.connect(dest);
        osc.start();
        for (const audioTrack of dest.stream.getAudioTracks()) {
          tracks.push(audioTrack);
        }
      }

      let videoCleaned = false;
      let audioCleaned = false;
      const cleanupVideo = () => {
        if (videoCleaned) return;
        videoCleaned = true;
        window.clearInterval(timerId);
      };
      const cleanupAudio = () => {
        if (audioCleaned) return;
        audioCleaned = true;
        try {
          osc?.stop();
        } catch {
          // ignore
        }
        try {
          osc?.disconnect();
        } catch {
          // ignore
        }
        try {
          gain?.disconnect();
        } catch {
          // ignore
        }
        if (audioCtx && audioCtx.state !== 'closed') {
          audioCtx.close().catch(() => {});
        }
      };

      for (const track of tracks) {
        const origStop = track.stop.bind(track);
        track.stop = () => {
          try {
            origStop();
          } finally {
            if (track.kind === 'video') {
              cleanupVideo();
            } else {
              cleanupAudio();
            }
          }
        };
      }

      window.addEventListener(
        'pagehide',
        () => {
          cleanupVideo();
          cleanupAudio();
        },
        { once: true },
      );

      return new MediaStream(tracks);
    };
  });
}

export async function waitForVideoPlaying(
  page: Page,
  selector = '#streamVideo',
  timeoutMs = 20_000,
): Promise<{ width: number; height: number; frames: number }> {
  const deadline = Date.now() + timeoutMs;
  let baseline: { frames: number; currentTime: number } | null = null;
  let lastSnapshot: Record<string, unknown> = { status: 'not_polled' };

  while (Date.now() < deadline) {
    const snap = await page.evaluate((sel) => {
      const video = document.querySelector(sel) as HTMLVideoElement | null;
      if (!video) {
        return { found: false as const, ready: false as const };
      }
      const hasStream = video.srcObject instanceof MediaStream;
      const width = video.videoWidth;
      const height = video.videoHeight;
      const readyState = video.readyState;
      const quality =
        typeof video.getVideoPlaybackQuality === 'function'
          ? video.getVideoPlaybackQuality()
          : null;
      const webkitFrames = (video as unknown as { webkitDecodedFrameCount?: number })
        .webkitDecodedFrameCount;
      const hasFrameCounter =
        typeof quality?.totalVideoFrames === 'number' || typeof webkitFrames === 'number';
      const frames = quality?.totalVideoFrames ?? webkitFrames ?? 0;
      const currentTime = Number.isFinite(video.currentTime) ? video.currentTime : 0;
      const ready = hasStream && width > 0 && height > 0 && readyState >= 2;
      return {
        found: true as const,
        ready,
        hasStream,
        hasFrameCounter,
        width,
        height,
        readyState,
        frames,
        currentTime,
        paused: video.paused,
      };
    }, selector);

    lastSnapshot = snap;

    if (snap.found && snap.ready) {
      if (
        !baseline ||
        snap.frames < baseline.frames ||
        snap.currentTime < baseline.currentTime
      ) {
        baseline = { frames: snap.frames, currentTime: snap.currentTime };
      } else if (
        snap.hasFrameCounter
          ? snap.frames > baseline.frames
          : snap.currentTime > baseline.currentTime
      ) {
        return {
          width: snap.width,
          height: snap.height,
          frames: snap.frames,
        };
      }
    }

    await new Promise((resolve) => setTimeout(resolve, 100));
  }

  throw new Error(
    `Timed out after ${timeoutMs}ms waiting for ${selector} to play. Last state: ${JSON.stringify(lastSnapshot)}`,
  );
}

export interface ObsWhipSession {
  location: string;
  stop(): Promise<void>;
}

export async function startSimulatedObsWhip(
  page: Page,
  opts: { whipUrl: string; bearerToken: string },
): Promise<ObsWhipSession> {
  const parsedUrl = new URL(opts.whipUrl);
  const aboutUrl = `${parsedUrl.origin}/about`;
  await page.goto(aboutUrl, { waitUntil: 'domcontentloaded' });

  const { sessionId, location } = await page.evaluate(
    async ({ whipUrl, bearerToken }) => {
      interface MediaSection {
        mediaType: string;
        mid: string | null;
        ufrag: string | null;
        pwd: string | null;
      }

      function parseSdpIceCredentials(sdp: string) {
        const lines = (sdp || '').split(/\r?\n/);
        const sessionCreds: { ufrag: string | null; pwd: string | null } = {
          ufrag: null,
          pwd: null,
        };
        const mediaSections: MediaSection[] = [];
        let currentMedia: MediaSection | null = null;

        for (const line of lines) {
          if (line.startsWith('m=')) {
            const mediaType = line.slice(2).split(' ')[0] || 'video';
            currentMedia = { mediaType, mid: null, ufrag: null, pwd: null };
            mediaSections.push(currentMedia);
            continue;
          }
          if (line.startsWith('a=ice-ufrag:')) {
            const ufrag = line.slice('a=ice-ufrag:'.length);
            if (currentMedia) currentMedia.ufrag = ufrag;
            else sessionCreds.ufrag = ufrag;
          } else if (line.startsWith('a=ice-pwd:')) {
            const pwd = line.slice('a=ice-pwd:'.length);
            if (currentMedia) currentMedia.pwd = pwd;
            else sessionCreds.pwd = pwd;
          } else if (line.startsWith('a=mid:') && currentMedia) {
            currentMedia.mid = line.slice('a=mid:'.length);
          }
        }
        return { sessionCreds, mediaSections };
      }

      function formatTrickleIceSdpFrags(localSdp: string, candidates: RTCIceCandidate[]) {
        const { sessionCreds, mediaSections } = parseSdpIceCredentials(localSdp);
        const groups = new Map<
          string,
          {
            ufrag: string;
            pwd: string;
            bySection: Map<string, { mediaType: string; mid: string; candidates: string[] }>;
          }
        >();

        for (const cand of candidates) {
          if (!cand?.candidate) continue;
          let section: MediaSection | null = null;
          if (cand.sdpMid !== null && cand.sdpMid !== undefined) {
            section = mediaSections.find((m) => m.mid === String(cand.sdpMid)) || null;
          }
          if (!section && typeof cand.sdpMLineIndex === 'number') {
            section = mediaSections[cand.sdpMLineIndex] || null;
          }
          if (!section && mediaSections.length > 0) {
            section = mediaSections[0];
          }

          const ufrag = section?.ufrag || sessionCreds.ufrag;
          const pwd = section?.pwd || sessionCreds.pwd;
          if (!ufrag || !pwd) continue;

          const mediaType = section?.mediaType || 'video';
          const mid = cand.sdpMid ?? section?.mid ?? null;
          const candLine = cand.candidate.startsWith('a=')
            ? cand.candidate
            : `a=${cand.candidate}`;
          const credKey = `${ufrag}\0${pwd}`;

          let group = groups.get(credKey);
          if (!group) {
            group = { ufrag, pwd, bySection: new Map() };
            groups.set(credKey, group);
          }
          const midKey = mid !== null && mid !== undefined && mid !== '' ? String(mid) : '';
          const sectionKey = `${mediaType}\0${midKey}`;
          if (!group.bySection.has(sectionKey)) {
            group.bySection.set(sectionKey, { mediaType, mid: midKey, candidates: [] });
          }
          group.bySection.get(sectionKey)!.candidates.push(candLine);
        }

        const payloads: string[] = [];
        for (const group of groups.values()) {
          const lines = [`a=ice-ufrag:${group.ufrag}`, `a=ice-pwd:${group.pwd}`];
          for (const sec of group.bySection.values()) {
            lines.push(`m=${sec.mediaType} 9 RTP/AVP 0`);
            if (sec.mid) {
              lines.push(`a=mid:${sec.mid}`);
            }
            for (const candLine of sec.candidates) {
              lines.push(candLine);
            }
          }
          payloads.push(`${lines.join('\r\n')}\r\n`);
        }
        return payloads;
      }

      const canvas = document.createElement('canvas');
      canvas.width = 640;
      canvas.height = 360;
      const ctx = canvas.getContext('2d');
      let frame = 0;
      const draw = () => {
        if (!ctx) return;
        frame += 1;
        ctx.fillStyle = '#0f172a';
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.fillStyle = '#38bdf8';
        ctx.fillRect((frame * 10) % (canvas.width - 60), 60, 60, 60);
        ctx.fillStyle = '#f8fafc';
        ctx.font = 'bold 28px monospace';
        ctx.fillText(`OBS SIM WHIP #${frame}`, 32, 200);
      };
      draw();
      const timerId = window.setInterval(draw, 50);

      const canvasStream = canvas.captureStream(20);
      const tracks: MediaStreamTrack[] = [...canvasStream.getVideoTracks()];

      let audioCtx: AudioContext | null = null;
      let osc: OscillatorNode | null = null;
      let gain: GainNode | null = null;
      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (AudioCtx) {
        audioCtx = new AudioCtx();
        if (audioCtx.state === 'suspended') {
          audioCtx.resume().catch(() => {});
        }
        osc = audioCtx.createOscillator();
        osc.type = 'sine';
        osc.frequency.value = 330;
        gain = audioCtx.createGain();
        gain.gain.value = 0.02;
        const dest = audioCtx.createMediaStreamDestination();
        osc.connect(gain);
        gain.connect(dest);
        osc.start();
        tracks.push(...dest.stream.getAudioTracks());
      }

      const stream = new MediaStream(tracks);
      const pc = new RTCPeerConnection({ iceServers: [] });
      let sessionUrl: string | null = null;
      let etag: string | null = null;
      let localOfferSdp = '';
      let stopped = false;
      let trickleSupported = true;
      let patchInFlight = false;
      const pendingCandidates: RTCIceCandidate[] = [];

      const cleanupMedia = () => {
        if (stopped) return;
        stopped = true;
        window.clearInterval(timerId);
        try {
          pc.onicecandidate = null;
          pc.onconnectionstatechange = null;
          pc.oniceconnectionstatechange = null;
          pc.close();
        } catch {
          // ignore
        }
        for (const t of tracks) {
          try {
            t.stop();
          } catch {
            // ignore
          }
        }
        try {
          osc?.stop();
        } catch {
          // ignore
        }
        if (audioCtx && audioCtx.state !== 'closed') {
          audioCtx.close().catch(() => {});
        }
      };

      const flushTrickleQueue = async () => {
        if (patchInFlight || stopped || !trickleSupported || !sessionUrl) return;
        patchInFlight = true;
        try {
          while (!stopped && trickleSupported && sessionUrl && pendingCandidates.length > 0) {
            const batch = pendingCandidates.splice(0, pendingCandidates.length);
            const sdp = pc.localDescription?.sdp || localOfferSdp;
            const payloads = formatTrickleIceSdpFrags(sdp, batch);
            for (const body of payloads) {
              if (stopped || !trickleSupported || !sessionUrl) break;
              const headers: Record<string, string> = {
                'Content-Type': 'application/trickle-ice-sdpfrag',
                Authorization: `Bearer ${bearerToken}`,
              };
              if (etag) {
                headers['If-Match'] = etag;
              }
              const patchResp = await fetch(sessionUrl, {
                method: 'PATCH',
                headers,
                body,
              });
              if (patchResp.status === 405 || patchResp.status === 501) {
                trickleSupported = false;
                pendingCandidates.length = 0;
                break;
              }
              if (patchResp.ok) {
                const nextEtag = patchResp.headers.get('etag');
                if (nextEtag) etag = nextEtag;
              }
            }
          }
        } finally {
          patchInFlight = false;
        }
      };

      pc.onicecandidate = (ev) => {
        if (stopped || !trickleSupported || !ev.candidate?.candidate) return;
        pendingCandidates.push(ev.candidate);
        if (sessionUrl) {
          flushTrickleQueue().catch(() => {});
        }
      };

      try {
        for (const track of tracks) {
          pc.addTransceiver(track, { direction: 'sendonly', streams: [stream] });
        }

        const offer = await pc.createOffer();
        await pc.setLocalDescription(offer);
        localOfferSdp = pc.localDescription?.sdp || offer.sdp || '';

        const postResp = await fetch(whipUrl, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/sdp',
            Authorization: `Bearer ${bearerToken}`,
          },
          body: localOfferSdp,
        });

        if (!postResp.ok) {
          const detail = await postResp.text().catch(() => '');
          throw new Error(`OBS WHIP POST failed (${postResp.status}): ${detail}`);
        }

        const rawLocation = postResp.headers.get('location');
        if (!rawLocation) {
          throw new Error('OBS WHIP POST response missing Location header');
        }
        sessionUrl = new URL(rawLocation, window.location.origin).toString();
        etag = postResp.headers.get('etag') || null;
        const answerSdp = await postResp.text();

        await pc.setRemoteDescription({ type: 'answer', sdp: answerSdp });
        if (pendingCandidates.length > 0) {
          await flushTrickleQueue();
        }

        await new Promise<void>((resolve, reject) => {
          const isIceConnected = () =>
            pc.iceConnectionState === 'connected' || pc.iceConnectionState === 'completed';
          const isConnConnected = () =>
            pc.connectionState === 'connected' ||
            (pc.connectionState as string) === 'completed';

          const isConnected = () => isIceConnected() && isConnConnected();
          const isFailed = () =>
            pc.iceConnectionState === 'failed' ||
            pc.iceConnectionState === 'closed' ||
            pc.connectionState === 'failed' ||
            pc.connectionState === 'closed';

          if (isConnected()) {
            resolve();
            return;
          }
          if (isFailed()) {
            reject(
              new Error(
                `OBS WHIP connection failed immediately (ice=${pc.iceConnectionState}, conn=${pc.connectionState})`,
              ),
            );
            return;
          }

          const timer = window.setTimeout(() => {
            cleanupListeners();
            reject(
              new Error(
                `Timed out waiting for OBS WHIP connection (ice=${pc.iceConnectionState}, conn=${pc.connectionState})`,
              ),
            );
          }, 15_000);

          const check = () => {
            if (isConnected()) {
              cleanupListeners();
              resolve();
            } else if (isFailed()) {
              cleanupListeners();
              reject(
                new Error(
                  `OBS WHIP connection failed (ice=${pc.iceConnectionState}, conn=${pc.connectionState})`,
                ),
              );
            }
          };

          const cleanupListeners = () => {
            window.clearTimeout(timer);
            pc.removeEventListener('iceconnectionstatechange', check);
            pc.removeEventListener('connectionstatechange', check);
          };

          pc.addEventListener('iceconnectionstatechange', check);
          pc.addEventListener('connectionstatechange', check);
        });

        const win = window as unknown as {
          __obsWhipCleanups?: Record<string, () => void>;
          __obsWhipNextId?: number;
        };
        if (!win.__obsWhipCleanups) win.__obsWhipCleanups = {};
        win.__obsWhipNextId = (win.__obsWhipNextId ?? 0) + 1;
        const id = `obs-${win.__obsWhipNextId}`;
        win.__obsWhipCleanups[id] = () => {
          cleanupMedia();
          delete win.__obsWhipCleanups?.[id];
        };

        return { sessionId: id, location: sessionUrl };
      } catch (err) {
        cleanupMedia();
        if (sessionUrl) {
          await fetch(sessionUrl, {
            method: 'DELETE',
            headers: { Authorization: `Bearer ${bearerToken}` },
          }).catch(() => {});
        }
        throw err;
      }
    },
    { whipUrl: opts.whipUrl, bearerToken: opts.bearerToken },
  );

  let stopPromise: Promise<void> | null = null;
  return {
    location,
    stop(): Promise<void> {
      if (stopPromise) return stopPromise;
      stopPromise = (async () => {
        await page
          .evaluate((id) => {
            const win = window as unknown as {
              __obsWhipCleanups?: Record<string, () => void>;
            };
            win.__obsWhipCleanups?.[id]?.();
          }, sessionId)
          .catch(() => {});

        await fetch(location, {
          method: 'DELETE',
          headers: {
            Authorization: `Bearer ${opts.bearerToken}`,
          },
        }).catch(() => {});
      })();
      return stopPromise;
    },
  };
}
