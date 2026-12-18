/**
 * Browser media capture (screen/camera/mic), Web Audio API mixer, VU meter,
 * local monitor routing, cover image compression/frame-snap, and clean device disposal.
 */

const RESOLUTION_CAPS = {
    '1440p': { width: 2560, height: 1440 },
    '1080p': { width: 1920, height: 1080 },
    '720p': { width: 1280, height: 720 },
};

const DEFAULT_COVER_OPTIONS = {
    maxWidth: 1280,
    maxHeight: 720,
    quality: 0.82,
    maxBytes: 500 * 1024,
};

function clampNumber(value, min, max, fallback) {
    const num = Number(value);
    if (!Number.isFinite(num)) return fallback;
    return Math.min(max, Math.max(min, num));
}

function normalizeContentHint(hint) {
    if (hint === 'motion' || hint === 'detail') return hint;
    return '';
}

function applyTrackContentHint(track, hint) {
    if (!track || !('contentHint' in track)) return;
    try {
        track.contentHint = normalizeContentHint(hint);
    } catch {
        // Ignore unsupported contentHint assignments.
    }
}

async function openScreenDisplayStream({ resolution = 'native', fps = 30, systemAudio = true } = {}) {
    if (!navigator.mediaDevices?.getDisplayMedia) {
        throw new Error('当前浏览器不支持屏幕共享');
    }
    const videoConstraints = buildVideoConstraints('screen', { resolution, fps });
    return navigator.mediaDevices.getDisplayMedia({
        video: Object.keys(videoConstraints).length > 0 ? videoConstraints : true,
        audio: systemAudio
            ? {
                echoCancellation: false,
                noiseSuppression: false,
                autoGainControl: false,
            }
            : false,
    });
}

function buildVideoConstraints(mode, { deviceId, resolution = '1080p', fps = 30 } = {}) {
    const constraints = {};
    if (resolution && resolution !== 'native' && RESOLUTION_CAPS[resolution]) {
        const cap = RESOLUTION_CAPS[resolution];
        if (mode === 'camera') {
            constraints.width = { ideal: cap.width, max: cap.width };
            constraints.height = { ideal: cap.height, max: cap.height };
        } else {
            constraints.width = { max: cap.width };
            constraints.height = { max: cap.height };
        }
    }

    const parsedFps = Number(fps);
    if (Number.isFinite(parsedFps) && parsedFps > 0) {
        constraints.frameRate = { ideal: parsedFps, max: parsedFps };
    }

    if (mode === 'camera' && deviceId) {
        constraints.deviceId = { exact: deviceId };
    }

    return constraints;
}

function buildMicAudioConstraints({ deviceId, audioMode = 'voice' } = {}) {
    const isMusic = audioMode === 'music';
    const constraints = isMusic
        ? {
            echoCancellation: false,
            noiseSuppression: false,
            autoGainControl: false,
            channelCount: { ideal: 2 },
        }
        : {
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
        };

    if (deviceId) {
        constraints.deviceId = { exact: deviceId };
    }
    return constraints;
}

async function getUserMediaWithDeviceFallback(constraints, kind) {
    if (!navigator.mediaDevices?.getUserMedia) {
        throw new Error('当前浏览器不支持媒体设备采集');
    }
    try {
        return await navigator.mediaDevices.getUserMedia(constraints);
    } catch (err) {
        const target = constraints?.[kind];
        if (
            err?.name === 'OverconstrainedError' &&
            target &&
            typeof target === 'object' &&
            'deviceId' in target
        ) {
            const retryConstraints = {
                ...constraints,
                [kind]: { ...target },
            };
            delete retryConstraints[kind].deviceId;
            return navigator.mediaDevices.getUserMedia(retryConstraints);
        }
        throw err;
    }
}

function canvasToBlob(canvas, mimeType, quality) {
    return new Promise((resolve) => {
        if (typeof canvas.toBlob !== 'function') {
            resolve(null);
            return;
        }
        canvas.toBlob((blob) => resolve(blob), mimeType, quality);
    });
}

function drawScaledCanvas(source, srcWidth, srcHeight, maxWidth, maxHeight) {
    const scale = Math.min(1, maxWidth / srcWidth, maxHeight / srcHeight);
    const width = Math.max(1, Math.round(srcWidth * scale));
    const height = Math.max(1, Math.round(srcHeight * scale));

    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext('2d');
    if (!ctx) {
        throw new Error('无法创建 Canvas 2D 上下文');
    }
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(source, 0, 0, width, height);
    return canvas;
}

async function encodeCoverCanvas(canvas, opts = {}) {
    const maxBytes = clampNumber(opts.maxBytes, 1024, 10 * 1024 * 1024, DEFAULT_COVER_OPTIONS.maxBytes);
    const initialQuality = clampNumber(opts.quality, 0.1, 1.0, DEFAULT_COVER_OPTIONS.quality);

    let mimeType = 'image/webp';
    let blob = await canvasToBlob(canvas, mimeType, initialQuality);
    if (!blob || blob.type !== 'image/webp') {
        mimeType = 'image/jpeg';
        blob = await canvasToBlob(canvas, mimeType, initialQuality);
    }
    if (!blob) {
        throw new Error('封面图片编码失败');
    }
    if (blob.size <= maxBytes) {
        return blob;
    }

    const stepQualities = [
        Math.max(0.2, initialQuality - 0.12),
        Math.max(0.2, initialQuality - 0.24),
        0.48,
        0.35,
        0.24,
    ].filter((q, idx, arr) => q < initialQuality && arr.indexOf(q) === idx);

    for (const q of stepQualities) {
        const candidate = await canvasToBlob(canvas, mimeType, q);
        if (candidate) {
            blob = candidate;
            if (blob.size <= maxBytes) {
                return blob;
            }
        }
    }

    // Last resort: downscale canvas dimensions if texture complexity exceeds maxBytes even at low quality.
    let currentCanvas = canvas;
    for (let attempt = 0; attempt < 2 && blob.size > maxBytes; attempt += 1) {
        const nextWidth = Math.max(160, Math.round(currentCanvas.width * 0.75));
        const nextHeight = Math.max(90, Math.round(currentCanvas.height * 0.75));
        currentCanvas = drawScaledCanvas(currentCanvas, currentCanvas.width, currentCanvas.height, nextWidth, nextHeight);
        for (const q of [0.65, 0.45, 0.3]) {
            const candidate = await canvasToBlob(currentCanvas, mimeType, q);
            if (candidate) {
                blob = candidate;
                if (blob.size <= maxBytes) {
                    return blob;
                }
            }
        }
    }

    return blob;
}

async function decodeImageSource(fileOrBlob) {
    if (typeof createImageBitmap === 'function') {
        try {
            const bitmap = await createImageBitmap(fileOrBlob);
            return {
                source: bitmap,
                width: bitmap.width,
                height: bitmap.height,
                release: () => bitmap.close?.(),
            };
        } catch {
            // Fall through to HTMLImageElement fallback.
        }
    }

    const objectUrl = URL.createObjectURL(fileOrBlob);
    try {
        const img = await new Promise((resolve, reject) => {
            const el = new Image();
            el.onload = () => resolve(el);
            el.onerror = () => reject(new Error('无法解析图片文件'));
            el.src = objectUrl;
        });
        return {
            source: img,
            width: img.naturalWidth || img.width,
            height: img.naturalHeight || img.height,
            release: () => URL.revokeObjectURL(objectUrl),
        };
    } catch (err) {
        URL.revokeObjectURL(objectUrl);
        throw err;
    }
}

/**
 * Compress and resize an uploaded or pasted image File/Blob into a <= 500 KB WebP (or JPEG fallback) Blob.
 * @param {Blob|File} fileOrBlob
 * @param {{ maxWidth?: number, maxHeight?: number, quality?: number, maxBytes?: number }} [opts]
 * @returns {Promise<Blob>}
 */
export async function compressImageFile(fileOrBlob, opts = {}) {
    if (!(fileOrBlob instanceof Blob)) {
        throw new Error('请选择有效的图片文件');
    }
    const maxWidth = clampNumber(opts.maxWidth, 64, 4096, DEFAULT_COVER_OPTIONS.maxWidth);
    const maxHeight = clampNumber(opts.maxHeight, 64, 4096, DEFAULT_COVER_OPTIONS.maxHeight);

    const decoded = await decodeImageSource(fileOrBlob);
    try {
        if (!decoded.width || !decoded.height) {
            throw new Error('图片尺寸无效');
        }
        const canvas = drawScaledCanvas(decoded.source, decoded.width, decoded.height, maxWidth, maxHeight);
        return await encodeCoverCanvas(canvas, opts);
    } finally {
        decoded.release();
    }
}

/**
 * Capture a frame from a live `<video>` element and encode it as a compressed cover Blob.
 * @param {HTMLVideoElement} videoEl
 * @param {{ maxWidth?: number, maxHeight?: number, quality?: number, maxBytes?: number }} [opts]
 * @returns {Promise<Blob>}
 */
export async function captureCoverBlob(videoEl, opts = {}) {
    if (!videoEl || !videoEl.videoWidth || !videoEl.videoHeight) {
        throw new Error('当前没有可截取的预览画面');
    }
    const maxWidth = clampNumber(opts.maxWidth, 64, 4096, DEFAULT_COVER_OPTIONS.maxWidth);
    const maxHeight = clampNumber(opts.maxHeight, 64, 4096, DEFAULT_COVER_OPTIONS.maxHeight);

    const canvas = drawScaledCanvas(videoEl, videoEl.videoWidth, videoEl.videoHeight, maxWidth, maxHeight);
    return encodeCoverCanvas(canvas, opts);
}

/**
 * Manages browser video/audio capture, preview reuse, Web Audio mixing, mic VU meter, and clean disposal.
 */
export class MediaCaptureManager {
    /**
     * @param {{ onTrackEnded?: (info: { source: string|null, track: MediaStreamTrack, isBroadcasting: boolean }) => void }} [options]
     */
    constructor(options = {}) {
        this.onTrackEndedCallback = typeof options.onTrackEnded === 'function' ? options.onTrackEnded : null;

        this.previewVideoStream = null;
        this.previewVideoSource = null;
        this.previewVideoSettings = null;

        this.micStream = null;
        this.micSettings = null;

        this.broadcastStream = null;
        this.isBroadcasting = false;

        this._ownedTracks = new Set();
        this._trackEndedListeners = new Map();
        this._previewVideoOpGen = 0;
        this._micOpGen = 0;

        this.audioCtx = null;
        this.audioDest = null;
        this.micSourceNode = null;
        this.sysSourceNode = null;
        this.micGainNode = null;
        this.micMuteNode = null;
        this.sysGainNode = null;
        this.monitorGainNode = null;
        this.analyserNode = null;

        this.mixState = {
            systemGain: 1.0,
            micGain: 1.0,
            micMuted: false,
            localMonitor: false,
            systemEnabled: true,
            micEnabled: true,
        };

        this.vuCallback = null;
        this.vuRafId = null;
        this.vuBuffer = null;
    }

    /**
     * Register or replace the callback invoked when an active video track ends externally (e.g. "Stop sharing").
     * @param {((info: { source: string|null, track: MediaStreamTrack, isBroadcasting: boolean }) => void)|null} callback
     */
    setOnTrackEnded(callback) {
        this.onTrackEndedCallback = typeof callback === 'function' ? callback : null;
    }

    _registerStreamTracks(stream, videoSourceLabel = null) {
        if (!stream) return;
        for (const track of stream.getTracks()) {
            this._ownedTracks.add(track);
            if (track.kind === 'video' && videoSourceLabel) {
                this._attachVideoTrackEnded(track, videoSourceLabel);
            }
        }
    }

    _attachVideoTrackEnded(track, source) {
        this._detachVideoTrackEnded(track);
        const handler = () => {
            this._detachVideoTrackEnded(track);
            this._ownedTracks.delete(track);
            if (this.previewVideoStream?.getVideoTracks().includes(track)) {
                const deadStream = this.previewVideoStream;
                this.previewVideoStream = null;
                this.previewVideoSource = null;
                this.previewVideoSettings = null;
                for (const audioTrack of deadStream.getAudioTracks()) {
                    this._stopTrack(audioTrack);
                }
                this._reconnectAudioSources();
            }
            this.onTrackEndedCallback?.({
                source,
                track,
                isBroadcasting: this.isBroadcasting,
            });
        };
        this._trackEndedListeners.set(track, handler);
        track.addEventListener('ended', handler);
    }

    _detachVideoTrackEnded(track) {
        const handler = this._trackEndedListeners.get(track);
        if (handler) {
            track.removeEventListener('ended', handler);
            this._trackEndedListeners.delete(track);
        }
    }

    _stopTrack(track) {
        if (!track) return;
        this._detachVideoTrackEnded(track);
        try {
            track.stop();
        } catch {
            // Ignore already-stopped track errors.
        }
        this._ownedTracks.delete(track);
    }

    _stopStream(stream) {
        if (!stream) return;
        for (const track of stream.getTracks()) {
            this._stopTrack(track);
        }
    }

    _getLiveTrack(stream, kind) {
        if (!stream) return null;
        const tracks = kind === 'video' ? stream.getVideoTracks() : stream.getAudioTracks();
        return tracks.find((t) => t.readyState === 'live') || null;
    }

    /**
     * Enumerate available camera and microphone input devices.
     * @returns {Promise<{ cameras: Array<object>, mics: Array<object> }>}
     */
    async listDevices() {
        if (!navigator.mediaDevices?.enumerateDevices) {
            return { cameras: [], mics: [] };
        }
        const devices = await navigator.mediaDevices.enumerateDevices();
        const cameras = [];
        const mics = [];

        for (const d of devices) {
            if (d.kind === 'videoinput') {
                cameras.push({
                    deviceId: d.deviceId,
                    label: d.label || `摄像头 ${cameras.length + 1}`,
                    kind: d.kind,
                    groupId: d.groupId,
                });
            } else if (d.kind === 'audioinput') {
                mics.push({
                    deviceId: d.deviceId,
                    label: d.label || `麦克风 ${mics.length + 1}`,
                    kind: d.kind,
                    groupId: d.groupId,
                });
            }
        }
        return { cameras, mics };
    }

    /**
     * Capture camera preview stream with requested device, resolution, and FPS constraints.
     * @param {{ deviceId?: string, resolution?: string, fps?: number }} [opts]
     * @returns {Promise<MediaStream>}
     */
    async startCameraPreview({ deviceId = '', resolution = '1080p', fps = 30 } = {}) {
        const opGen = ++this._previewVideoOpGen;
        const videoConstraints = buildVideoConstraints('camera', { deviceId, resolution, fps });
        // Release active camera before re-opening so single-handle V4L2/webcam drivers do not throw NotReadableError.
        if (this.previewVideoSource === 'camera') {
            this._releaseCurrentPreviewVideo();
        }
        const stream = await getUserMediaWithDeviceFallback({ video: videoConstraints, audio: false }, 'video');

        if (opGen !== this._previewVideoOpGen) {
            this._stopStream(stream);
            return null;
        }

        this._releaseCurrentPreviewVideo();
        this.previewVideoStream = stream;
        this.previewVideoSource = 'camera';
        this.previewVideoSettings = { deviceId: deviceId || '', resolution, fps: Number(fps) || 30 };
        this._registerStreamTracks(stream, 'camera');
        return stream;
    }

    /**
     * Prompt screen/window capture and store it as active preview stream.
     * @param {{ resolution?: string, fps?: number, systemAudio?: boolean }} [opts]
     * @returns {Promise<MediaStream|null>}
     */
    async startScreenPreview({ resolution = 'native', fps = 30, systemAudio = true } = {}) {
        const opGen = ++this._previewVideoOpGen;
        const stream = await openScreenDisplayStream({ resolution, fps, systemAudio });

        if (opGen !== this._previewVideoOpGen) {
            this._stopStream(stream);
            return null;
        }

        this._releaseCurrentPreviewVideo();
        this.previewVideoStream = stream;
        this.previewVideoSource = 'screen';
        this.previewVideoSettings = {
            resolution,
            fps: Number(fps) || 30,
            systemAudio: Boolean(systemAudio),
        };
        this._registerStreamTracks(stream, 'screen');
        this._reconnectAudioSources();
        return stream;
    }

    _releaseCurrentPreviewVideo() {
        if (!this.previewVideoStream) return;
        const old = this.previewVideoStream;
        this.previewVideoStream = null;
        this.previewVideoSource = null;
        this.previewVideoSettings = null;
        this._stopStream(old);
        this._reconnectAudioSources();
    }

    /**
     * Release the active preview video stream (e.g. when switching away from camera source)
     * and invalidate any in-flight camera/screen acquisition.
     */
    stopPreviewVideo() {
        this._previewVideoOpGen += 1;
        this._releaseCurrentPreviewVideo();
    }

    /**
     * Capture microphone preview stream and connect it to the Web Audio mixer & VU meter.
     * @param {{ deviceId?: string, audioMode?: 'voice'|'music', gain?: number, localMonitor?: boolean }} [opts]
     * @returns {Promise<MediaStream|null>}
     */
    async startMicPreview({ deviceId = '', audioMode = 'voice', gain, localMonitor } = {}) {
        const opGen = ++this._micOpGen;
        const audioConstraints = buildMicAudioConstraints({ deviceId, audioMode });
        const stream = await getUserMediaWithDeviceFallback({ audio: audioConstraints, video: false }, 'audio');

        if (opGen !== this._micOpGen) {
            this._stopStream(stream);
            return null;
        }

        if (this.micStream) {
            this._stopStream(this.micStream);
        }
        this.micStream = stream;
        this.micSettings = { deviceId: deviceId || '', audioMode };
        this._registerStreamTracks(stream);

        this.mixState.micEnabled = true;
        if (gain !== undefined) {
            this.mixState.micGain = clampNumber(gain, 0, 4, 1.0);
        }
        if (localMonitor !== undefined) {
            this.mixState.localMonitor = Boolean(localMonitor);
        }

        await this._ensureAudioGraph();
        if (opGen !== this._micOpGen) {
            return null;
        }
        this._reconnectAudioSources();
        this._applyMixGains();
        if (this.vuCallback) {
            this._startVuLoop();
        }
        return stream;
    }

    /**
     * Stop microphone preview stream and remove its source from the mixer.
     */
    stopMicPreview() {
        this._micOpGen += 1;
        if (!this.micStream) return;
        const old = this.micStream;
        this.micStream = null;
        this.micSettings = null;
        this._stopStream(old);
        this._reconnectAudioSources();
    }

    async _ensureAudioGraph() {
        const AudioCtx = window.AudioContext || window.webkitAudioContext;
        if (!AudioCtx) return false;

        if (!this.audioCtx || this.audioCtx.state === 'closed') {
            this.audioCtx = new AudioCtx();
            this.audioDest = this.audioCtx.createMediaStreamDestination();
            try {
                this.audioDest.channelCount = 2;
                this.audioDest.channelCountMode = 'explicit';
            } catch {
                // Keep browser default channel configuration when explicit stereo is unsupported.
            }
            for (const track of this.audioDest.stream.getTracks()) {
                this._ownedTracks.add(track);
            }

            this.micGainNode = this.audioCtx.createGain();
            this.micMuteNode = this.audioCtx.createGain();
            this.sysGainNode = this.audioCtx.createGain();
            this.monitorGainNode = this.audioCtx.createGain();

            this.analyserNode = this.audioCtx.createAnalyser();
            this.analyserNode.fftSize = 256;
            this.analyserNode.smoothingTimeConstant = 0.65;
            this.vuBuffer = new Uint8Array(this.analyserNode.fftSize);

            this.micGainNode.connect(this.analyserNode);
            this.micGainNode.connect(this.micMuteNode);
            this.micMuteNode.connect(this.audioDest);
            this.micMuteNode.connect(this.monitorGainNode);
            this.monitorGainNode.connect(this.audioCtx.destination);
            this.sysGainNode.connect(this.audioDest);
        }

        if (this.audioCtx.state === 'suspended') {
            try {
                await this.audioCtx.resume();
            } catch {
                // Ignore autoplay resume rejection before user interaction.
            }
        }
        return true;
    }

    _reconnectAudioSources() {
        if (this.micSourceNode) {
            try {
                this.micSourceNode.disconnect();
            } catch {
                // ignore
            }
            this.micSourceNode = null;
        }
        if (this.sysSourceNode) {
            try {
                this.sysSourceNode.disconnect();
            } catch {
                // ignore
            }
            this.sysSourceNode = null;
        }

        if (!this.audioCtx || this.audioCtx.state === 'closed') {
            return;
        }

        const micTrack = this._getLiveTrack(this.micStream, 'audio');
        if (micTrack && this.micGainNode) {
            this.micSourceNode = this.audioCtx.createMediaStreamSource(new MediaStream([micTrack]));
            this.micSourceNode.connect(this.micGainNode);
        }

        const sysTrack = this._getLiveTrack(this.previewVideoStream, 'audio');
        if (sysTrack && this.sysGainNode) {
            this.sysSourceNode = this.audioCtx.createMediaStreamSource(new MediaStream([sysTrack]));
            this.sysSourceNode.connect(this.sysGainNode);
        }
    }

    _applyMixGains() {
        const micActive = this.mixState.micEnabled && !this.mixState.micMuted;
        const sysEffective = this.mixState.systemEnabled ? this.mixState.systemGain : 0;
        const micMuteValue = micActive ? 1 : 0;
        const monitorValue = (this.mixState.localMonitor && micActive) ? 1 : 0;

        if (this.audioCtx && this.audioCtx.state !== 'closed') {
            const now = this.audioCtx.currentTime;
            this.sysGainNode?.gain.setValueAtTime(sysEffective, now);
            this.micGainNode?.gain.setValueAtTime(this.mixState.micGain, now);
            this.micMuteNode?.gain.setValueAtTime(micMuteValue, now);
            this.monitorGainNode?.gain.setValueAtTime(monitorValue, now);
            const usingMixedOutput =
                this.audioCtx.state === 'running' &&
                (!this.broadcastStream ||
                    this.audioDest?.stream
                        ?.getAudioTracks()
                        .some((t) => this.broadcastStream.getAudioTracks().includes(t)));
            if (usingMixedOutput) {
                return;
            }
        }

        // Fallback when Web Audio API is unavailable: toggle raw track enablement directly.
        const micTrack = this._getLiveTrack(this.micStream, 'audio');
        if (micTrack) {
            micTrack.enabled = micActive;
        }
        const sysTrack = this._getLiveTrack(this.previewVideoStream, 'audio');
        if (sysTrack) {
            sysTrack.enabled = this.mixState.systemEnabled && this.mixState.systemGain > 0;
        }
    }

    /**
     * Attach a real-time microphone VU meter callback receiving normalized levels in `[0, 1]`.
     * @param {(level0to1: number) => void} callback
     */
    attachVuMeter(callback) {
        this.vuCallback = typeof callback === 'function' ? callback : null;
        if (!this.vuCallback) {
            this.detachVuMeter();
            return;
        }
        this._startVuLoop();
    }

    _startVuLoop() {
        if (this.vuRafId !== null || !this.vuCallback) return;

        const tick = () => {
            if (!this.vuCallback) {
                this.vuRafId = null;
                return;
            }
            let level = 0;
            if (
                this.analyserNode &&
                this.vuBuffer &&
                this.mixState.micEnabled &&
                this._getLiveTrack(this.micStream, 'audio')
            ) {
                this.analyserNode.getByteTimeDomainData(this.vuBuffer);
                let sumSq = 0;
                for (let i = 0; i < this.vuBuffer.length; i += 1) {
                    const normalized = (this.vuBuffer[i] - 128) / 128;
                    sumSq += normalized * normalized;
                }
                const rms = Math.sqrt(sumSq / this.vuBuffer.length);
                level = Math.min(1, Math.max(0, rms * 3.2));
            }
            try {
                this.vuCallback(level);
            } catch {
                // Keep meter resilient against UI callback errors.
            }
            this.vuRafId = window.requestAnimationFrame(tick);
        };

        this.vuRafId = window.requestAnimationFrame(tick);
    }

    /**
     * Detach the microphone VU meter callback and stop its `requestAnimationFrame` loop.
     */
    detachVuMeter() {
        this.vuCallback = null;
        if (this.vuRafId !== null) {
            window.cancelAnimationFrame(this.vuRafId);
            this.vuRafId = null;
        }
    }

    /**
     * Update live audio mixer gains, mute state, and local ear-monitor routing.
     * @param {{ systemGain?: number, micGain?: number, micMuted?: boolean, localMonitor?: boolean, systemEnabled?: boolean, micEnabled?: boolean }} [mix]
     */
    setAudioMix({ systemGain, micGain, micMuted, localMonitor, systemEnabled, micEnabled } = {}) {
        if (systemGain !== undefined) {
            this.mixState.systemGain = clampNumber(systemGain, 0, 4, this.mixState.systemGain);
        }
        if (micGain !== undefined) {
            this.mixState.micGain = clampNumber(micGain, 0, 4, this.mixState.micGain);
        }
        if (micMuted !== undefined) {
            this.mixState.micMuted = Boolean(micMuted);
        }
        if (localMonitor !== undefined) {
            this.mixState.localMonitor = Boolean(localMonitor);
            if (this.mixState.localMonitor && this.audioCtx?.state === 'suspended') {
                this.audioCtx.resume().catch(() => {});
            }
        }
        if (systemEnabled !== undefined) {
            this.mixState.systemEnabled = Boolean(systemEnabled);
        }
        if (micEnabled !== undefined) {
            this.mixState.micEnabled = Boolean(micEnabled);
        }
        this._applyMixGains();
    }

    /**
     * Build the composite broadcast MediaStream, reusing active preview video/mic tracks when available
     * so screen-share never prompts twice.
     * @param {object} [settings]
     * @returns {Promise<MediaStream>}
     */
    async buildBroadcastStream(settings = {}) {
        const source = settings.source === 'camera' ? 'camera' : 'screen';
        const resolution = settings.resolution ?? settings.res ?? '1080p';
        const fps = Number(settings.fps ?? 30) || 30;
        const cameraDeviceId = settings.cameraDeviceId ?? settings.deviceId ?? '';
        const micDeviceId = settings.micDeviceId ?? settings.audioDeviceId ?? '';
        const audioMode = settings.audioMode ?? 'voice';
        const systemEnabled = settings.systemEnabled ?? settings.systemAudio ?? true;
        const micEnabled = settings.micEnabled ?? settings.micAudio ?? true;
        const contentHint = normalizeContentHint(settings.contentHint ?? settings.hint);

        this.setAudioMix({
            systemGain: settings.systemGain,
            micGain: settings.micGain,
            micMuted: settings.micMuted,
            localMonitor: settings.localMonitor,
            systemEnabled,
            micEnabled,
        });

        // Reuse active preview video track if compatible, preventing duplicate getDisplayMedia prompts.
        let videoTrack = this._getLiveTrack(this.previewVideoStream, 'video');
        if (source === 'screen') {
            if (this.previewVideoSource !== 'screen' || !videoTrack) {
                await this.startScreenPreview({ resolution, fps, systemAudio: systemEnabled });
                videoTrack = this._getLiveTrack(this.previewVideoStream, 'video');
            } else if (
                this.previewVideoSettings?.resolution !== resolution ||
                this.previewVideoSettings?.fps !== fps
            ) {
                const updatedConstraints = buildVideoConstraints('screen', { resolution, fps });
                try {
                    await videoTrack.applyConstraints(updatedConstraints);
                    this.previewVideoSettings = {
                        ...this.previewVideoSettings,
                        resolution,
                        fps,
                    };
                } catch {
                    // Best-effort: keep the reused screen track without triggering a second picker prompt.
                }
            }
        } else {
            const sameCamera =
                this.previewVideoSource === 'camera' &&
                videoTrack &&
                (this.previewVideoSettings?.deviceId || '') === (cameraDeviceId || '');
            if (!sameCamera) {
                await this.startCameraPreview({ deviceId: cameraDeviceId, resolution, fps });
                videoTrack = this._getLiveTrack(this.previewVideoStream, 'video');
            } else if (
                this.previewVideoSettings?.resolution !== resolution ||
                this.previewVideoSettings?.fps !== fps
            ) {
                const updatedConstraints = buildVideoConstraints('camera', {
                    deviceId: cameraDeviceId,
                    resolution,
                    fps,
                });
                try {
                    await videoTrack.applyConstraints(updatedConstraints);
                    this.previewVideoSettings = { deviceId: cameraDeviceId || '', resolution, fps };
                } catch {
                    await this.startCameraPreview({ deviceId: cameraDeviceId, resolution, fps });
                    videoTrack = this._getLiveTrack(this.previewVideoStream, 'video');
                }
            }
        }

        if (!videoTrack) {
            throw new Error('未能获取到有效的视频采集轨道');
        }
        applyTrackContentHint(videoTrack, contentHint);

        // Acquire or reuse microphone stream when enabled; release if disabled.
        if (micEnabled) {
            const liveMic = this._getLiveTrack(this.micStream, 'audio');
            const sameMic =
                liveMic &&
                (this.micSettings?.deviceId || '') === (micDeviceId || '') &&
                (this.micSettings?.audioMode || 'voice') === audioMode;
            if (!sameMic) {
                await this.startMicPreview({
                    deviceId: micDeviceId,
                    audioMode,
                    gain: this.mixState.micGain,
                    localMonitor: this.mixState.localMonitor,
                });
            }
        } else {
            this.stopMicPreview();
        }

        const sysTrack = systemEnabled ? this._getLiveTrack(this.previewVideoStream, 'audio') : null;
        const micTrack = micEnabled ? this._getLiveTrack(this.micStream, 'audio') : null;

        const outTracks = [videoTrack];
        const hasWebAudio = await this._ensureAudioGraph();
        const useWebAudio =
            hasWebAudio &&
            this.audioDest &&
            this.audioCtx?.state === 'running';
        if (useWebAudio) {
            // Always attach the stable mixed audio output track (silent when inputs are disabled)
            // so enabling mic/system audio live requires no SDP renegotiation across P2P or WHIP.
            this._reconnectAudioSources();
            this._applyMixGains();
            const mixedTrack = this._getLiveTrack(this.audioDest.stream, 'audio');
            if (mixedTrack) {
                outTracks.push(mixedTrack);
            }
        } else if (sysTrack || micTrack) {
            // Fallback when Web Audio API is unavailable or suspended: pass raw track directly.
            const singleTrack = micTrack || sysTrack;
            this._applyMixGains();
            if (singleTrack) {
                outTracks.push(singleTrack);
            }
        }

        this.broadcastStream = new MediaStream(outTracks);
        this.isBroadcasting = true;
        return this.broadcastStream;
    }

    /**
     * Acquire a replacement video track (preserving live broadcast if the user cancels the picker)
     * and swap it into the active broadcast stream for `RTCRtpSender.replaceTrack`.
     * @param {'screen'|'camera'} source
     * @param {object} [settings]
     * @returns {Promise<MediaStreamTrack>}
     */
    async switchVideoTrack(source, settings = {}) {
        const resolution = settings.resolution ?? settings.res ?? '1080p';
        const fps = Number(settings.fps ?? 30) || 30;
        const cameraDeviceId = settings.cameraDeviceId ?? settings.deviceId ?? '';
        const systemEnabled = settings.systemEnabled ?? settings.systemAudio ?? this.mixState.systemEnabled;
        const contentHint = normalizeContentHint(settings.contentHint ?? settings.hint);

        let newStream;
        if (source === 'camera') {
            const videoConstraints = buildVideoConstraints('camera', {
                deviceId: cameraDeviceId,
                resolution,
                fps,
            });
            try {
                newStream = await getUserMediaWithDeviceFallback({ video: videoConstraints, audio: false }, 'video');
            } catch (err) {
                if (
                    this.previewVideoSource === 'camera' &&
                    (err?.name === 'NotReadableError' || err?.name === 'AbortError')
                ) {
                    // Single-handle drivers require releasing the active camera handle before re-opening.
                    this.stopPreviewVideo();
                    newStream = await getUserMediaWithDeviceFallback({ video: videoConstraints, audio: false }, 'video');
                } else {
                    throw err;
                }
            }
        } else {
            newStream = await openScreenDisplayStream({ resolution, fps, systemAudio: systemEnabled });
        }

        const newVideoTrack = this._getLiveTrack(newStream, 'video');
        if (!newVideoTrack) {
            this._stopStream(newStream);
            throw new Error('未能获取到新的视频轨道');
        }

        applyTrackContentHint(newVideoTrack, contentHint);

        const oldPreviewStream = this.previewVideoStream;
        const oldVideoTracks = this.broadcastStream ? [...this.broadcastStream.getVideoTracks()] : [];

        this.previewVideoStream = newStream;
        this.previewVideoSource = source;
        this.previewVideoSettings = {
            deviceId: source === 'camera' ? (cameraDeviceId || '') : undefined,
            resolution,
            fps,
            systemAudio: source === 'screen' ? Boolean(systemEnabled) : false,
        };
        this._registerStreamTracks(newStream, source);

        if (this.broadcastStream) {
            for (const oldTrack of oldVideoTracks) {
                this.broadcastStream.removeTrack(oldTrack);
            }
            this.broadcastStream.addTrack(newVideoTrack);
        }

        this._reconnectAudioSources();
        this._applyMixGains();

        if (oldPreviewStream && oldPreviewStream !== newStream) {
            this._stopStream(oldPreviewStream);
        }
        for (const oldTrack of oldVideoTracks) {
            if (oldTrack !== newVideoTrack) {
                this._stopTrack(oldTrack);
            }
        }

        return newVideoTrack;
    }

    /**
     * Get the currently active preview video MediaStream, if any.
     * @returns {MediaStream|null}
     */
    getPreviewVideoStream() {
        return this.previewVideoStream;
    }

    /**
     * Get the currently active broadcast composite MediaStream, if any.
     * @returns {MediaStream|null}
     */
    getBroadcastStream() {
        return this.broadcastStream;
    }

    /**
     * Stop preview-only devices when closing the modal without going live.
     * If a broadcast is already live, only detaches the modal VU loop without interrupting the broadcast.
     */
    async stopPreviewOnly() {
        this.detachVuMeter();
        if (this.isBroadcasting) {
            return;
        }
        await this.stopAll();
    }

    /**
     * Stop every captured MediaStreamTrack, cancel VU rAF loops, and close AudioContext cleanly.
     */
    async stopAll() {
        this.isBroadcasting = false;
        this.detachVuMeter();

        const tracksToStop = new Set(this._ownedTracks);
        for (const stream of [this.broadcastStream, this.previewVideoStream, this.micStream]) {
            if (stream) {
                for (const t of stream.getTracks()) {
                    tracksToStop.add(t);
                }
            }
        }
        for (const track of tracksToStop) {
            this._stopTrack(track);
        }

        this.broadcastStream = null;
        this.previewVideoStream = null;
        this.previewVideoSource = null;
        this.previewVideoSettings = null;
        this.micStream = null;
        this.micSettings = null;

        for (const node of [
            this.micSourceNode,
            this.sysSourceNode,
            this.micGainNode,
            this.micMuteNode,
            this.sysGainNode,
            this.monitorGainNode,
            this.analyserNode,
            this.audioDest,
        ]) {
            if (node && typeof node.disconnect === 'function') {
                try {
                    node.disconnect();
                } catch {
                    // ignore
                }
            }
        }

        this.micSourceNode = null;
        this.sysSourceNode = null;
        this.micGainNode = null;
        this.micMuteNode = null;
        this.sysGainNode = null;
        this.monitorGainNode = null;
        this.analyserNode = null;
        this.audioDest = null;
        this.vuBuffer = null;

        const ctx = this.audioCtx;
        this.audioCtx = null;
        if (ctx && ctx.state !== 'closed' && typeof ctx.close === 'function') {
            try {
                await ctx.close();
            } catch {
                // ignore
            }
        }
    }
}

MediaCaptureManager.prototype.compressImageFile = compressImageFile;
MediaCaptureManager.prototype.captureCoverBlob = captureCoverBlob;
