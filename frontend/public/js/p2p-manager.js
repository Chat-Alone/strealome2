/**
 * Host 1-to-N and Viewer 1-to-1 WebRTC P2P mesh managers with Trickle ICE queuing,
 * 8-second viewer ICE connection watchdog, bitrate/track hot-swapping, and stats aggregation.
 */

import {
    applyCodecPreference,
    applyVideoSenderParameters,
    extractRtcStats,
} from './whip-whep.js';

const DEFAULT_WATCHDOG_MS = 8000;

function serializeIceCandidate(candidate) {
    if (!candidate) return null;
    if (typeof candidate.toJSON === 'function') {
        return candidate.toJSON();
    }
    return {
        candidate: candidate.candidate,
        sdpMid: candidate.sdpMid ?? null,
        sdpMLineIndex: candidate.sdpMLineIndex ?? null,
        usernameFragment: candidate.usernameFragment ?? null,
    };
}

/**
 * Host-side 1-to-N P2P WebRTC peer manager.
 */
export class P2pHostManager {
    constructor() {
        this.streamId = null;
        this.stream = null;
        this.iceServers = [];
        this.ws = null;
        this.encodingOpts = {};
        this.onPeerCountChange = null;

        /** @type {Map<number, { viewerId: number, pc: RTCPeerConnection, videoSender: RTCRtpSender|null, pendingRemoteIce: Array<object>, closed: boolean }>} */
        this.peers = new Map();
        this.graceTimerId = null;
    }

    /**
     * Initialize or refresh the P2P host session for a live local MediaStream.
     * Cancels any pending grace-close timer if the stream switches back to P2P.
     * @param {{ streamId: string, stream: MediaStream, iceServers?: Array<object>, ws: object, encodingOpts?: { codec?: string, maxBitrateBps?: number, degradationPreference?: string }, onPeerCountChange?: (count: number) => void }} opts
     */
    init({
        streamId,
        stream,
        iceServers = [],
        ws,
        encodingOpts = {},
        onPeerCountChange = null,
    } = {}) {
        this.cancelGraceClose();
        if (this.streamId && this.streamId !== streamId) {
            this.closeAll();
        }
        this.streamId = streamId || null;
        this.stream = stream || null;
        this.iceServers = Array.isArray(iceServers) ? iceServers : [];
        this.ws = ws || null;
        this.encodingOpts = { ...encodingOpts };
        this.onPeerCountChange = typeof onPeerCountChange === 'function' ? onPeerCountChange : null;
    }

    /**
     * Cancel an active Make-Before-Break grace teardown timer.
     */
    cancelGraceClose() {
        if (this.graceTimerId !== null) {
            clearTimeout(this.graceTimerId);
            this.graceTimerId = null;
        }
    }

    /**
     * Update live encoding options stored for new and existing peer connections.
     * @param {{ codec?: string, maxBitrateBps?: number, degradationPreference?: string }} opts
     */
    setEncodingOpts(opts = {}) {
        this.encodingOpts = {
            ...this.encodingOpts,
            ...opts,
        };
    }

    _closePeerEntry(entry) {
        if (!entry || entry.closed) return;
        entry.closed = true;
        entry.pendingRemoteIce = [];
        entry.videoSender = null;
        const pc = entry.pc;
        if (pc) {
            pc.onicecandidate = null;
            pc.oniceconnectionstatechange = null;
            pc.onconnectionstatechange = null;
            try {
                pc.close();
            } catch {
                // Ignore close errors on already-closed connections.
            }
        }
    }

    async _flushPendingIce(entry) {
        if (!entry || entry.closed || !entry.pc?.remoteDescription) return;
        const queued = entry.pendingRemoteIce.splice(0, entry.pendingRemoteIce.length);
        for (const candidate of queued) {
            if (entry.closed || !entry.pc || entry.pc.signalingState === 'closed') break;
            try {
                await entry.pc.addIceCandidate(candidate);
            } catch (err) {
                console.warn(`[p2p-host] failed to add queued ICE for viewer ${entry.viewerId}:`, err);
            }
        }
    }

    /**
     * Handle `rtc_peer_join`: create a dedicated RTCPeerConnection, attach local tracks,
     * configure codec/bitrate/degradation preferences, and send `rtc_offer`.
     * @param {number} viewerId
     */
    async handlePeerJoin(viewerId) {
        const id = Number(viewerId);
        if (!Number.isFinite(id) || !this.streamId || !this.stream || !this.ws) {
            return;
        }

        // Replace any stale connection for the same viewer (e.g. fast page refresh).
        if (this.peers.has(id)) {
            this.handlePeerLeave(id);
        }

        const pc = new RTCPeerConnection({ iceServers: this.iceServers });
        const entry = {
            viewerId: id,
            pc,
            videoSender: null,
            pendingRemoteIce: [],
            closed: false,
        };
        this.peers.set(id, entry);
        this.onPeerCountChange?.(this.peers.size);

        pc.onicecandidate = (event) => {
            if (entry.closed || !event.candidate?.candidate || !this.streamId) return;
            const candidate = serializeIceCandidate(event.candidate);
            if (!candidate) return;
            this.ws?.sendRtc?.('rtc_ice', {
                stream_id: this.streamId,
                target_user_id: id,
                candidate,
            });
        };

        pc.onconnectionstatechange = () => {
            if (entry.closed) return;
            if (pc.connectionState === 'failed' || pc.connectionState === 'closed') {
                this.handlePeerLeave(id);
            }
        };

        try {
            for (const track of this.stream.getTracks()) {
                let transceiver = null;
                let sender = null;
                if (typeof pc.addTransceiver === 'function') {
                    transceiver = pc.addTransceiver(track, {
                        direction: 'sendonly',
                        streams: [this.stream],
                    });
                    sender = transceiver.sender;
                } else {
                    sender = pc.addTrack(track, this.stream);
                    transceiver = pc.getTransceivers?.().find((t) => t.sender === sender) || null;
                }

                if (track.kind === 'video') {
                    entry.videoSender = sender;
                    if (transceiver && this.encodingOpts?.codec) {
                        applyCodecPreference(transceiver, this.encodingOpts.codec);
                    }
                    try {
                        await applyVideoSenderParameters(sender, {
                            maxBitrateBps: this.encodingOpts?.maxBitrateBps,
                            degradationPreference: this.encodingOpts?.degradationPreference,
                        });
                    } catch {
                        // Some browsers require SDP negotiation before setParameters; re-applied after answer.
                    }
                }
            }

            if (entry.closed || this.peers.get(id) !== entry) return;

            const offer = await pc.createOffer();
            if (entry.closed || this.peers.get(id) !== entry) return;

            await pc.setLocalDescription(offer);
            if (entry.closed || this.peers.get(id) !== entry) return;

            const sdp = pc.localDescription?.sdp || offer.sdp;
            this.ws?.sendRtc?.('rtc_offer', {
                stream_id: this.streamId,
                target_user_id: id,
                sdp,
            });
        } catch (err) {
            console.error(`[p2p-host] failed to create offer for viewer ${id}:`, err);
            if (this.peers.get(id) === entry) {
                this.handlePeerLeave(id);
            }
        }
    }

    /**
     * Handle `rtc_answer` from a viewer and flush queued remote ICE candidates.
     * @param {number} fromId
     * @param {string} sdp
     */
    async handleAnswer(fromId, sdp) {
        const id = Number(fromId);
        const entry = this.peers.get(id);
        if (!entry || entry.closed || !entry.pc || entry.pc.signalingState === 'closed' || !sdp) {
            return;
        }

        try {
            await entry.pc.setRemoteDescription({ type: 'answer', sdp });
            await this._flushPendingIce(entry);

            if (!entry.closed && entry.videoSender && entry.pc.signalingState !== 'closed') {
                await applyVideoSenderParameters(entry.videoSender, {
                    maxBitrateBps: this.encodingOpts?.maxBitrateBps,
                    degradationPreference: this.encodingOpts?.degradationPreference,
                }).catch(() => {});
            }
        } catch (err) {
            console.warn(`[p2p-host] handleAnswer failed for viewer ${id}:`, err);
        }
    }

    /**
     * Handle `rtc_ice` from a viewer, queuing candidates until `remoteDescription` is applied.
     * @param {number} fromId
     * @param {object} candidate
     */
    async handleIce(fromId, candidate) {
        const id = Number(fromId);
        const entry = this.peers.get(id);
        if (!entry || entry.closed || !entry.pc || entry.pc.signalingState === 'closed' || !candidate) {
            return;
        }

        if (!entry.pc.remoteDescription) {
            entry.pendingRemoteIce.push(candidate);
            return;
        }

        try {
            await entry.pc.addIceCandidate(candidate);
        } catch (err) {
            console.warn(`[p2p-host] addIceCandidate failed for viewer ${id}:`, err);
        }
    }

    /**
     * Handle `rtc_peer_leave` or local cleanup for a specific viewer.
     * @param {number} viewerId
     */
    handlePeerLeave(viewerId) {
        const id = Number(viewerId);
        const entry = this.peers.get(id);
        if (!entry) return;
        this.peers.delete(id);
        this._closePeerEntry(entry);
        this.onPeerCountChange?.(this.peers.size);
    }

    /**
     * Dynamically update `maxBitrate` across all active P2P peer video senders.
     * @param {number} bps
     */
    async setMaxBitrate(bps) {
        this.encodingOpts.maxBitrateBps = bps;
        const tasks = [];
        for (const entry of this.peers.values()) {
            if (entry.closed || !entry.videoSender || entry.pc?.signalingState === 'closed') {
                continue;
            }
            tasks.push(
                applyVideoSenderParameters(entry.videoSender, {
                    maxBitrateBps: bps,
                    degradationPreference: this.encodingOpts?.degradationPreference,
                }).catch((err) => {
                    console.warn(`[p2p-host] setMaxBitrate failed for viewer ${entry.viewerId}:`, err);
                }),
            );
        }
        await Promise.all(tasks);
    }

    /**
     * Seamlessly replace the outbound video track across all active P2P peers without renegotiation.
     * @param {MediaStreamTrack} track
     */
    async replaceVideoTrack(track) {
        if (!track) return;
        const tasks = [];
        for (const entry of this.peers.values()) {
            if (entry.closed || !entry.videoSender || entry.pc?.signalingState === 'closed') {
                continue;
            }
            tasks.push(
                (async () => {
                    await entry.videoSender.replaceTrack(track);
                    await applyVideoSenderParameters(entry.videoSender, {
                        maxBitrateBps: this.encodingOpts?.maxBitrateBps,
                        degradationPreference: this.encodingOpts?.degradationPreference,
                    }).catch(() => {});
                })(),
            );
        }
        await Promise.all(tasks);
    }

    /**
     * Aggregate instantaneous outbound stats across all active P2P peers.
     * @returns {Promise<{ peerCount: number, bitrateKbps: number|null, width: number|null, height: number|null, fps: number|null, codec: string|null, rttMs: number|null, packetLossPct: number|null, candidatePairType: string|null }>}
     */
    async getStats() {
        const entries = [...this.peers.values()].filter(
            (e) => !e.closed && e.pc && e.pc.connectionState !== 'closed',
        );
        if (entries.length === 0) {
            return {
                peerCount: 0,
                bitrateKbps: null,
                width: null,
                height: null,
                fps: null,
                codec: null,
                rttMs: null,
                packetLossPct: null,
                candidatePairType: null,
            };
        }

        const results = await Promise.all(
            entries.map((entry) => extractRtcStats(entry.pc, 'outbound').catch(() => null)),
        );

        let totalBitrate = 0;
        let hasBitrate = false;
        let width = null;
        let height = null;
        let fps = null;
        let codec = null;
        let maxRtt = null;
        let maxLoss = null;
        let candidatePairType = null;

        for (const st of results) {
            if (!st) continue;
            if (typeof st.bitrateKbps === 'number') {
                totalBitrate += st.bitrateKbps;
                hasBitrate = true;
            }
            if (width === null && st.width !== null) width = st.width;
            if (height === null && st.height !== null) height = st.height;
            if (fps === null && st.fps !== null) fps = st.fps;
            if (codec === null && st.codec !== null) codec = st.codec;
            if (typeof st.rttMs === 'number') {
                maxRtt = maxRtt === null ? st.rttMs : Math.max(maxRtt, st.rttMs);
            }
            if (typeof st.packetLossPct === 'number') {
                maxLoss = maxLoss === null ? st.packetLossPct : Math.max(maxLoss, st.packetLossPct);
            }
            if (candidatePairType === null && st.candidatePairType) {
                candidatePairType = st.candidatePairType;
            }
        }

        return {
            peerCount: entries.length,
            bitrateKbps: hasBitrate ? Math.round(totalBitrate) : null,
            width,
            height,
            fps,
            codec,
            rttMs: maxRtt,
            packetLossPct: maxLoss,
            candidatePairType,
        };
    }

    /**
     * Keep existing P2P peers alive for `graceMs` during SFU cutover so viewers finish Make-Before-Break,
     * then tear down all P2P peer connections.
     * @param {number} [graceMs=3000]
     */
    closeAllWithGrace(graceMs = 3000) {
        this.cancelGraceClose();
        this.graceTimerId = window.setTimeout(() => {
            this.graceTimerId = null;
            this.closeAll();
        }, Math.max(0, Number(graceMs) || 0));
    }

    /**
     * Immediately close all P2P peer connections and reset state.
     */
    closeAll() {
        this.cancelGraceClose();
        for (const entry of this.peers.values()) {
            this._closePeerEntry(entry);
        }
        this.peers.clear();
        this.streamId = null;
        this.stream = null;
        this.onPeerCountChange?.(0);
    }
}

/**
 * Viewer-side 1-to-1 P2P WebRTC receiver with 8-second ICE watchdog fallback.
 */
export class P2pViewerManager {
    constructor() {
        this.streamId = null;
        this.iceServers = [];
        this.ws = null;
        this.pc = null;
        this.remoteStream = null;
        this.hostUserId = null;
        this.pendingRemoteIce = [];

        this.watchdogTimerId = null;
        this.failedReported = false;
        this.connectedFired = false;
        this.closed = false;

        this.onTrack = null;
        this.onConnected = null;
        this.onFailed = null;
    }

    /**
     * Begin P2P viewer reception: notify publisher via `rtc_viewer_ready` and start 8s ICE watchdog.
     * @param {{ streamId: string, iceServers?: Array<object>, ws: object, onTrack?: (stream: MediaStream, event: RTCTrackEvent) => void, onConnected?: () => void, onFailed?: (reason: string) => void, timeoutMs?: number }} opts
     */
    start({
        streamId,
        iceServers = [],
        ws,
        onTrack = null,
        onConnected = null,
        onFailed = null,
        timeoutMs = DEFAULT_WATCHDOG_MS,
    } = {}) {
        this.close();

        if (!streamId || !ws) {
            throw new Error('缺少 streamId 或 WebSocket 信令客户端');
        }

        this.closed = false;
        this.failedReported = false;
        this.connectedFired = false;
        this.hostUserId = null;
        this.pendingRemoteIce = [];

        this.streamId = streamId;
        this.iceServers = Array.isArray(iceServers) ? iceServers : [];
        this.ws = ws;
        this.onTrack = typeof onTrack === 'function' ? onTrack : null;
        this.onConnected = typeof onConnected === 'function' ? onConnected : null;
        this.onFailed = typeof onFailed === 'function' ? onFailed : null;

        this.remoteStream = new MediaStream();
        this.pc = new RTCPeerConnection({ iceServers: this.iceServers });

        this.pc.ontrack = (event) => {
            if (this.closed || !this.remoteStream) return;
            if (event.track && !this.remoteStream.getTracks().includes(event.track)) {
                this.remoteStream.addTrack(event.track);
            }
            this.onTrack?.(this.remoteStream, event);
        };

        this.pc.onicecandidate = (event) => {
            if (this.closed || !event.candidate?.candidate || this.hostUserId === null || !this.streamId) {
                return;
            }
            const candidate = serializeIceCandidate(event.candidate);
            if (!candidate) return;
            this.ws?.sendRtc?.('rtc_ice', {
                stream_id: this.streamId,
                target_user_id: this.hostUserId,
                candidate,
            });
        };

        this.pc.oniceconnectionstatechange = () => {
            if (this.closed || !this.pc) return;
            const state = this.pc.iceConnectionState;
            if (state === 'connected' || state === 'completed') {
                this._clearWatchdog();
                if (!this.connectedFired) {
                    this.connectedFired = true;
                    this.onConnected?.();
                }
            } else if (state === 'failed') {
                this._reportFailure('ice_failed');
            }
        };

        this.pc.onconnectionstatechange = () => {
            if (this.closed || !this.pc) return;
            if (this.pc.connectionState === 'connected') {
                this._clearWatchdog();
                if (!this.connectedFired) {
                    this.connectedFired = true;
                    this.onConnected?.();
                }
            } else if (this.pc.connectionState === 'failed') {
                this._reportFailure('connection_failed');
            }
        };

        const watchdogMs = Math.max(1000, Number(timeoutMs) || DEFAULT_WATCHDOG_MS);
        this.watchdogTimerId = window.setTimeout(() => {
            this.watchdogTimerId = null;
            if (!this.closed && !this.connectedFired) {
                this._reportFailure('ice_timeout');
            }
        }, watchdogMs);

        this.ws.sendRtc('rtc_viewer_ready', {
            stream_id: this.streamId,
        });
    }

    _clearWatchdog() {
        if (this.watchdogTimerId !== null) {
            clearTimeout(this.watchdogTimerId);
            this.watchdogTimerId = null;
        }
    }

    _reportFailure(reason) {
        this._clearWatchdog();
        if (this.closed || this.failedReported) return;
        this.failedReported = true;
        if (this.streamId) {
            this.ws?.sendRtc?.('rtc_p2p_failed', {
                stream_id: this.streamId,
                reason,
            });
        }
        this.onFailed?.(reason);
    }

    async _flushPendingIce() {
        if (this.closed || !this.pc?.remoteDescription) return;
        const queued = this.pendingRemoteIce.splice(0, this.pendingRemoteIce.length);
        for (const candidate of queued) {
            if (this.closed || !this.pc || this.pc.signalingState === 'closed') break;
            try {
                await this.pc.addIceCandidate(candidate);
            } catch (err) {
                console.warn('[p2p-viewer] failed to add queued ICE candidate:', err);
            }
        }
    }

    /**
     * Handle `rtc_offer` from publisher: set remote description, flush queued ICE, create & send `rtc_answer`.
     * @param {number} fromId
     * @param {string} sdp
     */
    async handleOffer(fromId, sdp) {
        if (this.closed || !this.pc || this.pc.signalingState === 'closed' || !sdp) {
            return;
        }
        this.hostUserId = Number(fromId);

        try {
            await this.pc.setRemoteDescription({ type: 'offer', sdp });
            await this._flushPendingIce();

            if (this.closed || !this.pc || this.pc.signalingState === 'closed') return;

            const answer = await this.pc.createAnswer();
            if (this.closed || !this.pc || this.pc.signalingState === 'closed') return;

            await this.pc.setLocalDescription(answer);
            if (this.closed || !this.pc) return;

            this.ws?.sendRtc?.('rtc_answer', {
                stream_id: this.streamId,
                target_user_id: this.hostUserId,
                sdp: this.pc.localDescription?.sdp || answer.sdp,
            });
        } catch (err) {
            console.error('[p2p-viewer] handleOffer failed:', err);
            this._reportFailure('offer_error');
        }
    }

    /**
     * Handle `rtc_ice` from publisher, queuing candidates until `remoteDescription` is applied.
     * @param {number} fromId
     * @param {object} candidate
     */
    async handleIce(fromId, candidate) {
        if (this.closed || !this.pc || this.pc.signalingState === 'closed' || !candidate) {
            return;
        }
        if (this.hostUserId !== null && Number(fromId) !== this.hostUserId) {
            return;
        }

        if (!this.pc.remoteDescription) {
            this.pendingRemoteIce.push(candidate);
            return;
        }

        try {
            await this.pc.addIceCandidate(candidate);
        } catch (err) {
            console.warn('[p2p-viewer] addIceCandidate failed:', err);
        }
    }

    /**
     * Collect instantaneous inbound WebRTC stats for the active P2P viewer peer connection.
     */
    async getStats() {
        return extractRtcStats(this.pc, 'inbound');
    }

    /**
     * Close the P2P viewer RTCPeerConnection, cancel watchdog timer, and stop remote tracks.
     */
    close() {
        this.closed = true;
        this._clearWatchdog();
        this.pendingRemoteIce = [];
        this.hostUserId = null;

        const stream = this.remoteStream;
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

        const pc = this.pc;
        this.pc = null;
        if (pc) {
            pc.ontrack = null;
            pc.onicecandidate = null;
            pc.oniceconnectionstatechange = null;
            pc.onconnectionstatechange = null;
            try {
                pc.close();
            } catch {
                // ignore
            }
        }

        this.streamId = null;
        this.connectedFired = false;
        this.failedReported = false;
    }
}
