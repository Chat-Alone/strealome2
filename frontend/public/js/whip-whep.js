/**
 * RFC 9725 WHIP/WHEP client, Trickle ICE SDP-fragment signaling, WebRTC codec/bitrate helpers,
 * and instantaneous delta-based RTC stats extraction.
 */

const CODEC_MIME_MAP = {
    H264: 'video/h264',
    VP9: 'video/vp9',
    AV1: 'video/av1',
};

const MIME_TO_CODEC_LABEL = {
    'video/h264': 'H264',
    'video/vp9': 'VP9',
    'video/av1': 'AV1',
};

const DEGRADATION_PREF_MAP = {
    motion: 'maintain-framerate',
    'maintain-framerate': 'maintain-framerate',
    detail: 'maintain-resolution',
    'maintain-resolution': 'maintain-resolution',
    balanced: 'balanced',
};

// WeakMap keyed by RTCPeerConnection so previous stats samples are GC'd when the PC closes.
const statsHistoryMap = new WeakMap();

/**
 * Query browser WebRTC video capabilities and return supported selectable codecs in priority order.
 * @returns {Array<'H264'|'VP9'|'AV1'>}
 */
export function getSupportedVideoCodecs() {
    if (typeof RTCRtpSender === 'undefined' || typeof RTCRtpSender.getCapabilities !== 'function') {
        return [];
    }
    const caps = RTCRtpSender.getCapabilities('video');
    if (!caps || !Array.isArray(caps.codecs)) {
        return [];
    }
    const supported = new Set();
    for (const codec of caps.codecs) {
        const mime = codec?.mimeType?.toLowerCase();
        if (mime && MIME_TO_CODEC_LABEL[mime]) {
            supported.add(MIME_TO_CODEC_LABEL[mime]);
        }
    }
    return ['H264', 'VP9', 'AV1'].filter((c) => supported.has(c));
}

/**
 * Prioritize a preferred video codec on a video RTCRtpTransceiver while keeping RTX/fallback codecs intact.
 * @param {RTCRtpTransceiver} transceiver
 * @param {string} codec `'auto'|'H264'|'VP9'|'AV1'`
 * @returns {boolean}
 */
export function applyCodecPreference(transceiver, codec) {
    if (!transceiver || typeof transceiver.setCodecPreferences !== 'function') {
        return false;
    }
    if (!codec || codec === 'auto') {
        return false;
    }
    const targetMime = CODEC_MIME_MAP[String(codec).toUpperCase()];
    if (!targetMime) {
        return false;
    }

    const caps =
        (typeof RTCRtpSender !== 'undefined' && RTCRtpSender.getCapabilities?.('video')) ||
        (typeof RTCRtpReceiver !== 'undefined' && RTCRtpReceiver.getCapabilities?.('video'));
    if (!caps || !Array.isArray(caps.codecs) || caps.codecs.length === 0) {
        return false;
    }

    const preferred = [];
    const others = [];
    for (const entry of caps.codecs) {
        if (entry?.mimeType?.toLowerCase() === targetMime) {
            preferred.push(entry);
        } else {
            others.push(entry);
        }
    }
    if (preferred.length === 0) {
        return false;
    }

    try {
        transceiver.setCodecPreferences([...preferred, ...others]);
        return true;
    } catch {
        return false;
    }
}

function buildSenderParams(sender, { maxBitrateBps, degradationPreference } = {}) {
    const params = sender.getParameters();
    if (!Array.isArray(params.encodings) || params.encodings.length === 0) {
        params.encodings = [{}];
    }

    const parsedBitrate = Number(maxBitrateBps);
    if (Number.isFinite(parsedBitrate) && parsedBitrate > 0) {
        const bps = Math.round(parsedBitrate);
        for (const enc of params.encodings) {
            enc.maxBitrate = bps;
        }
    }

    const mappedDegPref = DEGRADATION_PREF_MAP[degradationPreference] || null;
    if (mappedDegPref) {
        params.degradationPreference = mappedDegPref;
    }

    return { params, mappedDegPref };
}

/**
 * Apply maxBitrate and degradationPreference (`motion` -> `maintain-framerate`, `detail` -> `maintain-resolution`,
 * `balanced` -> `balanced`) to a video RTCRtpSender.
 * @param {RTCRtpSender} sender
 * @param {{ maxBitrateBps?: number, degradationPreference?: string }} [opts]
 * @returns {Promise<void>}
 */
export async function applyVideoSenderParameters(sender, { maxBitrateBps, degradationPreference } = {}) {
    if (!sender || typeof sender.getParameters !== 'function' || typeof sender.setParameters !== 'function') {
        return;
    }

    const { params, mappedDegPref } = buildSenderParams(sender, {
        maxBitrateBps,
        degradationPreference,
    });

    try {
        await sender.setParameters(params);
    } catch (err) {
        if (!mappedDegPref) {
            throw err;
        }
        // Re-fetch fresh parameters (new transactionId) without degradationPreference so maxBitrate still applies.
        const { params: retryParams } = buildSenderParams(sender, {
            maxBitrateBps,
            degradationPreference: null,
        });
        await sender.setParameters(retryParams);
    }
}

function formatCandidatePairType(byId, pair) {
    if (!pair) return null;
    const local = byId.get(pair.localCandidateId);
    const remote = byId.get(pair.remoteCandidateId);
    const localType = local?.candidateType || null;
    const remoteType = remote?.candidateType || null;
    const proto = local?.protocol || remote?.protocol || null;

    let label = null;
    if (localType && remoteType) {
        label = `${localType}→${remoteType}`;
    } else {
        label = localType || remoteType;
    }
    if (!label) return null;
    return proto ? `${label} (${proto})` : label;
}

function extractCodecName(byId, codecId) {
    if (!codecId) return null;
    const codecStat = byId.get(codecId);
    if (!codecStat?.mimeType) return null;
    return codecStat.mimeType.replace(/^video\//i, '').toUpperCase();
}

/**
 * Extract instantaneous bitrate and quality diagnostics from an RTCPeerConnection.
 * Uses per-PC previous `{ bytes, timestamp }` snapshots so `bitrateKbps` reflects live throughput,
 * not cumulative session averages.
 * @param {RTCPeerConnection|null} pc
 * @param {'outbound'|'inbound'} [direction='outbound']
 * @returns {Promise<{ bitrateKbps: number|null, width: number|null, height: number|null, fps: number|null, codec: string|null, rttMs: number|null, packetLossPct: number|null, candidatePairType: string|null }|null>}
 */
export async function extractRtcStats(pc, direction = 'outbound') {
    if (!pc || pc.connectionState === 'closed' || typeof pc.getStats !== 'function') {
        return null;
    }

    let report;
    try {
        report = await pc.getStats();
    } catch {
        return null;
    }

    const byId = new Map();
    report.forEach((stat) => byId.set(stat.id, stat));

    let pcHistory = statsHistoryMap.get(pc);
    if (!pcHistory) {
        pcHistory = { outbound: new Map(), inbound: new Map() };
        statsHistoryMap.set(pc, pcHistory);
    }
    const prevMap = direction === 'inbound' ? pcHistory.inbound : pcHistory.outbound;
    const rtpType = direction === 'inbound' ? 'inbound-rtp' : 'outbound-rtp';
    const bytesKey = direction === 'inbound' ? 'bytesReceived' : 'bytesSent';

    let primaryVideoRtp = null;
    let totalBitrateKbps = 0;
    let hasBitrateDelta = false;

    for (const stat of byId.values()) {
        if (stat.type !== rtpType) continue;
        const kind = stat.kind || stat.mediaType;
        if (kind === 'video') {
            const currentBytes = Number(stat[bytesKey] || 0);
            const prevBytes = Number(primaryVideoRtp?.[bytesKey] || -1);
            if (!primaryVideoRtp || currentBytes > prevBytes) {
                primaryVideoRtp = stat;
            }
        }

        const bytes = stat[bytesKey];
        const timestamp = stat.timestamp;
        if (typeof bytes === 'number' && typeof timestamp === 'number') {
            const prev = prevMap.get(stat.id);
            if (prev && timestamp > prev.timestamp && bytes >= prev.bytes) {
                totalBitrateKbps += ((bytes - prev.bytes) * 8) / (timestamp - prev.timestamp);
                hasBitrateDelta = true;
            }
            prevMap.set(stat.id, {
                bytes,
                timestamp,
                packetsLost: typeof stat.packetsLost === 'number' ? stat.packetsLost : 0,
                packetsReceived: typeof stat.packetsReceived === 'number' ? stat.packetsReceived : 0,
            });
        }
    }

    // Selected ICE candidate pair lookup
    let selectedPair = null;
    for (const stat of byId.values()) {
        if (stat.type === 'transport' && stat.selectedCandidatePairId) {
            selectedPair = byId.get(stat.selectedCandidatePairId) || null;
            if (selectedPair) break;
        }
    }
    if (!selectedPair) {
        for (const stat of byId.values()) {
            if (
                stat.type === 'candidate-pair' &&
                stat.state === 'succeeded' &&
                (stat.selected || stat.nominated)
            ) {
                selectedPair = stat;
                break;
            }
        }
    }

    let rttMs =
        typeof selectedPair?.currentRoundTripTime === 'number'
            ? Math.round(selectedPair.currentRoundTripTime * 1000)
            : null;
    const candidatePairType = formatCandidatePairType(byId, selectedPair);

    let packetLossPct = null;
    if (direction === 'outbound') {
        let remoteInbound = primaryVideoRtp?.remoteId ? byId.get(primaryVideoRtp.remoteId) : null;
        if (!remoteInbound) {
            for (const stat of byId.values()) {
                if (
                    stat.type === 'remote-inbound-rtp' &&
                    (stat.kind || stat.mediaType) === 'video'
                ) {
                    remoteInbound = stat;
                    break;
                }
            }
        }
        if (remoteInbound) {
            if (typeof remoteInbound.fractionLost === 'number') {
                packetLossPct = Number((Math.max(0, remoteInbound.fractionLost) * 100).toFixed(2));
            } else if (
                typeof remoteInbound.packetsLost === 'number' &&
                typeof primaryVideoRtp?.packetsSent === 'number' &&
                primaryVideoRtp.packetsSent > 0
            ) {
                const lost = Math.max(0, remoteInbound.packetsLost);
                packetLossPct = Number(((lost / (lost + primaryVideoRtp.packetsSent)) * 100).toFixed(2));
            }
            if (rttMs === null && typeof remoteInbound.roundTripTime === 'number') {
                rttMs = Math.round(remoteInbound.roundTripTime * 1000);
            }
        }
    } else if (primaryVideoRtp) {
        const lostNow = typeof primaryVideoRtp.packetsLost === 'number' ? Math.max(0, primaryVideoRtp.packetsLost) : null;
        const recvNow = typeof primaryVideoRtp.packetsReceived === 'number' ? Math.max(0, primaryVideoRtp.packetsReceived) : null;
        if (lostNow !== null && recvNow !== null) {
            const prevVideo = pcHistory.inbound.get(`loss:${primaryVideoRtp.id}`);
            if (prevVideo) {
                const dLost = Math.max(0, lostNow - prevVideo.packetsLost);
                const dRecv = Math.max(0, recvNow - prevVideo.packetsReceived);
                const total = dLost + dRecv;
                packetLossPct = total > 0 ? Number(((dLost / total) * 100).toFixed(2)) : 0;
            }
            pcHistory.inbound.set(`loss:${primaryVideoRtp.id}`, {
                packetsLost: lostNow,
                packetsReceived: recvNow,
            });
        }
    }

    const width = typeof primaryVideoRtp?.frameWidth === 'number' ? primaryVideoRtp.frameWidth : null;
    const height = typeof primaryVideoRtp?.frameHeight === 'number' ? primaryVideoRtp.frameHeight : null;
    const fps =
        typeof primaryVideoRtp?.framesPerSecond === 'number'
            ? Math.round(primaryVideoRtp.framesPerSecond)
            : null;
    const codec = extractCodecName(byId, primaryVideoRtp?.codecId);

    return {
        bitrateKbps: hasBitrateDelta ? Math.round(totalBitrateKbps) : null,
        width,
        height,
        fps,
        codec,
        rttMs,
        packetLossPct,
        candidatePairType,
    };
}

function parseSdpIceCredentials(sdp) {
    const sessionCreds = { ufrag: null, pwd: null };
    const mediaSections = [];
    let currentMedia = null;

    for (const rawLine of String(sdp || '').split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line) continue;

        if (line.startsWith('m=')) {
            const mediaType = line.slice(2).trim().split(/\s+/)[0] || 'video';
            currentMedia = {
                mediaType,
                mid: null,
                ufrag: sessionCreds.ufrag,
                pwd: sessionCreds.pwd,
            };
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

function formatTrickleIceSdpFrags(localSdp, candidates) {
    const { sessionCreds, mediaSections } = parseSdpIceCredentials(localSdp);
    const groups = new Map();

    for (const cand of candidates) {
        if (!cand?.candidate) continue;

        let section = null;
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
        const candLine = cand.candidate.startsWith('a=') ? cand.candidate : `a=${cand.candidate}`;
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
        group.bySection.get(sectionKey).candidates.push(candLine);
    }

    const payloads = [];
    for (const group of groups.values()) {
        const lines = [`a=ice-ufrag:${group.ufrag}`, `a=ice-pwd:${group.pwd}`];
        for (const sec of group.bySection.values()) {
            // RFC 8840 §9.2 & RFC 9725 §4.2 require each pseudo-media-description to begin with `m=`.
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

function waitForIceGatheringComplete(pc, timeoutMs = 2000) {
    if (!pc || pc.iceGatheringState === 'complete') {
        return Promise.resolve();
    }
    return new Promise((resolve) => {
        let timerId = null;
        const finish = () => {
            if (timerId !== null) {
                clearTimeout(timerId);
                timerId = null;
            }
            pc.removeEventListener?.('icegatheringstatechange', onChange);
            resolve();
        };
        const onChange = () => {
            if (pc.iceGatheringState === 'complete') {
                finish();
            }
        };
        pc.addEventListener?.('icegatheringstatechange', onChange);
        timerId = window.setTimeout(finish, timeoutMs);
    });
}

/**
 * Shared RFC 9725 WHIP/WHEP HTTP signaling + Trickle ICE session lifecycle handler.
 */
class RtcSignalingSession {
    constructor(callbacks = {}) {
        this.pc = null;
        this.sessionUrl = null;
        this.etag = null;
        this.localOfferSdp = '';
        this.stopped = false;
        this.trickleSupported = true;
        this.pendingCandidates = [];
        this.patchInFlight = false;
        this.pagehideHandler = null;
        this.authHeader = null;

        this.onConnectionStateChange = callbacks.onConnectionStateChange || null;
        this.onIceConnectionStateChange = callbacks.onIceConnectionStateChange || null;
    }

    initPeerConnection(iceServers = []) {
        this.pc = new RTCPeerConnection({ iceServers });
        this.pc.onconnectionstatechange = () => {
            if (this.pc) {
                this.onConnectionStateChange?.(this.pc.connectionState, this.pc);
            }
        };
        this.pc.oniceconnectionstatechange = () => {
            if (this.pc) {
                this.onIceConnectionStateChange?.(this.pc.iceConnectionState, this.pc);
            }
        };
        this.pc.onicecandidate = (event) => {
            if (this.stopped || !this.trickleSupported || !event.candidate?.candidate) {
                return;
            }
            this.pendingCandidates.push(event.candidate);
            if (this.sessionUrl) {
                this._flushTrickleQueue();
            }
        };
        return this.pc;
    }

    _registerPagehide() {
        this._unregisterPagehide();
        if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
            this.pagehideHandler = () => {
                this.stop({ keepalive: true });
            };
            window.addEventListener('pagehide', this.pagehideHandler);
        }
    }

    _unregisterPagehide() {
        if (this.pagehideHandler && typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
            window.removeEventListener('pagehide', this.pagehideHandler);
            this.pagehideHandler = null;
        }
    }

    _buildAuthHeaders(baseHeaders = {}) {
        const headers = { ...baseHeaders };
        if (this.authHeader) {
            headers.Authorization = this.authHeader;
        }
        return headers;
    }

    async negotiate({ endpointUrl, bearerToken = null, trickleIce = true, gatherTimeoutMs = 2000 }) {
        if (!this.pc) {
            throw new Error('RTCPeerConnection 尚未初始化');
        }
        this.authHeader = bearerToken ? `Bearer ${bearerToken}` : null;
        this.trickleSupported = Boolean(trickleIce);
        this._registerPagehide();

        const offer = await this.pc.createOffer();
        await this.pc.setLocalDescription(offer);

        if (!this.trickleSupported) {
            await waitForIceGatheringComplete(this.pc, gatherTimeoutMs);
        }

        if (this.stopped) {
            throw new Error('会话在协商完成前已取消');
        }

        this.localOfferSdp = this.pc.localDescription?.sdp || offer.sdp || '';

        const response = await fetch(endpointUrl, {
            method: 'POST',
            credentials: 'same-origin',
            headers: this._buildAuthHeaders({
                'Content-Type': 'application/sdp',
            }),
            body: this.localOfferSdp,
        });

        if (!response.ok) {
            const detail = (await response.text().catch(() => '')).trim();
            throw new Error(detail ? `信令协商失败 (${response.status}): ${detail}` : `信令协商失败 (${response.status})`);
        }

        const rawLocation = response.headers.get('location');
        const baseHref = typeof window !== 'undefined' && window.location?.href
            ? window.location.href
            : 'http://localhost/';
        const resolvedUrl = rawLocation ? new URL(rawLocation, baseHref).toString() : null;
        const etag = response.headers.get('etag') || null;
        const answerSdp = await response.text();

        // Guard against concurrent stop() while POST was in flight so no upstream session leaks.
        if (this.stopped || !this.pc || this.pc.signalingState === 'closed') {
            if (resolvedUrl) {
                fetch(resolvedUrl, {
                    method: 'DELETE',
                    credentials: 'same-origin',
                    headers: this._buildAuthHeaders(),
                    keepalive: true,
                }).catch(() => {});
            }
            return { aborted: true };
        }

        this.sessionUrl = resolvedUrl;
        this.etag = etag;

        await this.pc.setRemoteDescription({ type: 'answer', sdp: answerSdp });
        if (this.stopped || !this.pc || this.pc.signalingState === 'closed') {
            return { aborted: true };
        }
        if (this.sessionUrl && this.trickleSupported && this.pendingCandidates.length > 0) {
            this._flushTrickleQueue();
        }

        return {
            aborted: false,
            location: this.sessionUrl,
            etag: this.etag,
        };
    }

    async _flushTrickleQueue() {
        if (this.patchInFlight || this.stopped || !this.trickleSupported || !this.sessionUrl) {
            return;
        }
        this.patchInFlight = true;
        try {
            while (!this.stopped && this.trickleSupported && this.sessionUrl && this.pendingCandidates.length > 0) {
                const batch = this.pendingCandidates.splice(0, this.pendingCandidates.length);
                const sdp = this.pc?.localDescription?.sdp || this.localOfferSdp;
                const payloads = formatTrickleIceSdpFrags(sdp, batch);

                for (const body of payloads) {
                    if (this.stopped || !this.trickleSupported || !this.sessionUrl) break;
                    const headers = this._buildAuthHeaders({
                        'Content-Type': 'application/trickle-ice-sdpfrag',
                    });
                    if (this.etag) {
                        headers['If-Match'] = this.etag;
                    }

                    const resp = await fetch(this.sessionUrl, {
                        method: 'PATCH',
                        credentials: 'same-origin',
                        headers,
                        body,
                    });

                    if (resp.status === 405 || resp.status === 501) {
                        // Server does not support Trickle ICE PATCH: disable non-fatally and continue.
                        this.trickleSupported = false;
                        this.pendingCandidates = [];
                        break;
                    }

                    if (resp.ok) {
                        const nextEtag = resp.headers.get('etag');
                        if (nextEtag) {
                            this.etag = nextEtag;
                        }
                    } else if (resp.status !== 404 && resp.status !== 412) {
                        console.warn(`[whip-whep] Trickle ICE PATCH returned ${resp.status}`);
                    }
                }
            }
        } catch (err) {
            if (!this.stopped) {
                console.warn('[whip-whep] Trickle ICE PATCH error:', err);
            }
        } finally {
            this.patchInFlight = false;
        }
    }

    async stop({ keepalive = false } = {}) {
        const alreadyStopped = this.stopped;
        this.stopped = true;
        this._unregisterPagehide();
        this.pendingCandidates = [];

        const deleteUrl = this.sessionUrl;
        const authHeaders = this._buildAuthHeaders();
        this.sessionUrl = null;
        this.etag = null;

        if (this.pc) {
            const pc = this.pc;
            this.pc = null;
            pc.onicecandidate = null;
            pc.onconnectionstatechange = null;
            pc.oniceconnectionstatechange = null;
            pc.ontrack = null;
            try {
                pc.close();
            } catch {
                // ignore
            }
        }

        if (!alreadyStopped && deleteUrl) {
            try {
                await fetch(deleteUrl, {
                    method: 'DELETE',
                    credentials: 'same-origin',
                    headers: authHeaders,
                    keepalive: Boolean(keepalive),
                });
            } catch {
                // Best-effort session teardown.
            }
        }
    }
}

/**
 * RFC 9725 WHIP publisher managing local outbound RTCPeerConnection, codec/bitrate parameters,
 * live `replaceVideoTrack`, and Trickle ICE signaling.
 */
export class WhipPublisher {
    /**
     * @param {{ onConnectionStateChange?: Function, onIceConnectionStateChange?: Function }} [options]
     */
    constructor(options = {}) {
        this.defaultCallbacks = options;
        this.session = null;
        this.videoSender = null;
        this.maxBitrateBps = null;
        this.degradationPreference = 'balanced';
    }

    /**
     * Start WHIP publishing for the given local MediaStream.
     * @param {{ whipUrl: string, stream: MediaStream, iceServers?: Array<object>, maxBitrateBps?: number, codec?: string, degradationPreference?: string, bearerToken?: string, onConnectionStateChange?: Function, onIceConnectionStateChange?: Function, trickleIce?: boolean }} opts
     */
    async start({
        whipUrl,
        stream,
        iceServers = [],
        maxBitrateBps,
        codec = 'auto',
        degradationPreference = 'balanced',
        bearerToken = null,
        onConnectionStateChange,
        onIceConnectionStateChange,
        trickleIce = true,
    } = {}) {
        if (!whipUrl) throw new Error('缺少 WHIP 推流地址');
        if (!stream) throw new Error('缺少待推流的媒体流');

        await this.stop();

        this.maxBitrateBps = maxBitrateBps ?? null;
        this.degradationPreference = degradationPreference || 'balanced';

        const session = new RtcSignalingSession({
            onConnectionStateChange: onConnectionStateChange || this.defaultCallbacks.onConnectionStateChange,
            onIceConnectionStateChange: onIceConnectionStateChange || this.defaultCallbacks.onIceConnectionStateChange,
        });
        this.session = session;

        try {
            const pc = session.initPeerConnection(iceServers);
            this.videoSender = null;

            for (const track of stream.getTracks()) {
                let transceiver = null;
                let sender = null;
                if (typeof pc.addTransceiver === 'function') {
                    transceiver = pc.addTransceiver(track, {
                        direction: 'sendonly',
                        streams: [stream],
                    });
                    sender = transceiver.sender;
                } else {
                    sender = pc.addTrack(track, stream);
                    transceiver = pc.getTransceivers?.().find((t) => t.sender === sender) || null;
                }

                if (track.kind === 'video') {
                    this.videoSender = sender;
                    if (transceiver) {
                        applyCodecPreference(transceiver, codec);
                    }
                    try {
                        await applyVideoSenderParameters(sender, {
                            maxBitrateBps: this.maxBitrateBps,
                            degradationPreference: this.degradationPreference,
                        });
                    } catch {
                        // Some browsers require negotiation before setParameters; re-applied after answer.
                    }
                }
            }

            const result = await session.negotiate({
                endpointUrl: whipUrl,
                bearerToken,
                trickleIce,
            });
            if (result.aborted) {
                return null;
            }

            if (this.videoSender) {
                await applyVideoSenderParameters(this.videoSender, {
                    maxBitrateBps: this.maxBitrateBps,
                    degradationPreference: this.degradationPreference,
                });
            }
            return result;
        } catch (err) {
            await this.stop();
            throw err;
        }
    }

    /**
     * Dynamically update maximum outbound video bitrate without renegotiation.
     * @param {number} bps
     */
    async setMaxBitrate(bps) {
        this.maxBitrateBps = bps;
        if (this.videoSender && this.session?.pc && this.session.pc.signalingState !== 'closed') {
            await applyVideoSenderParameters(this.videoSender, {
                maxBitrateBps: bps,
                degradationPreference: this.degradationPreference,
            });
        }
    }

    /**
     * Seamlessly swap the outbound video track via `RTCRtpSender.replaceTrack`.
     * @param {MediaStreamTrack} track
     */
    async replaceVideoTrack(track) {
        if (!this.videoSender || !this.session?.pc || this.session.pc.signalingState === 'closed') {
            throw new Error('WHIP 视频发送器未就绪');
        }
        await this.videoSender.replaceTrack(track);
        await applyVideoSenderParameters(this.videoSender, {
            maxBitrateBps: this.maxBitrateBps,
            degradationPreference: this.degradationPreference,
        });
    }

    /**
     * Collect instantaneous outbound WebRTC stats.
     */
    async getStats() {
        return extractRtcStats(this.session?.pc || null, 'outbound');
    }

    /**
     * Close RTCPeerConnection and send `DELETE` to the WHIP session `Location`.
     * @param {{ keepalive?: boolean }} [opts]
     */
    async stop({ keepalive = false } = {}) {
        const session = this.session;
        this.session = null;
        this.videoSender = null;
        if (session) {
            await session.stop({ keepalive });
        }
    }
}

/**
 * RFC 9725 / WHEP draft player managing inbound `recvonly` RTCPeerConnection and Trickle ICE signaling.
 */
export class WhepPlayer {
    /**
     * @param {{ onConnectionStateChange?: Function, onIceConnectionStateChange?: Function }} [options]
     */
    constructor(options = {}) {
        this.defaultCallbacks = options;
        this.session = null;
        this.remoteStream = null;
    }

    /**
     * Start WHEP playback from the given endpoint.
     * @param {{ whepUrl: string, iceServers?: Array<object>, onTrack?: (stream: MediaStream, event: RTCTrackEvent) => void, onConnectionStateChange?: Function, onIceConnectionStateChange?: Function, trickleIce?: boolean }} opts
     */
    async start({
        whepUrl,
        iceServers = [],
        onTrack,
        onConnectionStateChange,
        onIceConnectionStateChange,
        trickleIce = true,
    } = {}) {
        if (!whepUrl) throw new Error('缺少 WHEP 拉流地址');

        await this.stop();

        const session = new RtcSignalingSession({
            onConnectionStateChange: onConnectionStateChange || this.defaultCallbacks.onConnectionStateChange,
            onIceConnectionStateChange: onIceConnectionStateChange || this.defaultCallbacks.onIceConnectionStateChange,
        });
        this.session = session;
        this.remoteStream = new MediaStream();

        try {
            const pc = session.initPeerConnection(iceServers);
            pc.addTransceiver('video', { direction: 'recvonly' });
            pc.addTransceiver('audio', { direction: 'recvonly' });

            pc.ontrack = (event) => {
                if (session.stopped || !this.remoteStream) return;
                if (event.track && !this.remoteStream.getTracks().includes(event.track)) {
                    this.remoteStream.addTrack(event.track);
                }
                onTrack?.(this.remoteStream, event);
            };

            const result = await session.negotiate({
                endpointUrl: whepUrl,
                trickleIce,
            });
            if (result.aborted) {
                return null;
            }
            return result;
        } catch (err) {
            await this.stop();
            throw err;
        }
    }

    /**
     * Collect instantaneous inbound WebRTC stats.
     */
    async getStats() {
        return extractRtcStats(this.session?.pc || null, 'inbound');
    }

    /**
     * Close RTCPeerConnection, stop received tracks, and send `DELETE` to the WHEP session `Location`.
     * @param {{ keepalive?: boolean }} [opts]
     */
    async stop({ keepalive = false } = {}) {
        const session = this.session;
        const stream = this.remoteStream;
        this.session = null;
        this.remoteStream = null;

        if (stream) {
            for (const track of stream.getTracks()) {
                try {
                    track.stop();
                } catch {
                    // ignore
                }
            }
        }
        if (session) {
            await session.stop({ keepalive });
        }
    }
}
