/**
 * BroadcastPanel manages the two-column Broadcast Console modal (Browser Live & OBS WHIP tabs),
 * localStorage preference persistence, live preview & VU meter lifecycle, cover management
 * (upload, Ctrl+V paste, frame snapshot, delete), and live host control bar (`#hostLiveBar`).
 */

import {
    deleteRoomCover,
    fetchObsCredentials,
    resetObsCredentials,
    updateRoomName,
    uploadRoomCover,
} from './api.js';
import { captureCoverBlob, compressImageFile } from './capture.js';
import { showErrorToast, showSuccessToast, showWarningToast } from './chat.js';
import { getSupportedVideoCodecs } from './whip-whep.js';

const PREFS_STORAGE_KEY = 'strealome_broadcast_prefs_v1';

const SCENE_PRESETS = {
    game: { res: '1080p', fps: 60, bitrateMbps: 6.0, hint: 'motion' },
    code: { res: 'native', fps: 30, bitrateMbps: 4.0, hint: 'detail' },
    lite: { res: '720p', fps: 30, bitrateMbps: 2.0, hint: 'balanced' },
};

const CODEC_LABELS = {
    auto: '自动',
    H264: 'H.264',
    VP9: 'VP9',
    AV1: 'AV1',
};

const DEFAULT_PREFS = {
    source: 'screen',
    preset: 'code',
    res: 'native',
    fps: 30,
    bitrateMbps: 4.0,
    codec: 'auto',
    hint: 'detail',
    audioMode: 'voice',
    sysAudio: true,
    sysGain: 100,
    micAudio: true,
    micGain: 100,
    transport: 'auto',
    p2pLimit: 3,
    cameraDeviceId: '',
    micDeviceId: '',
    mirrorPreview: false,
};

function clamp(val, min, max, fallback) {
    const num = Number(val);
    if (!Number.isFinite(num)) return fallback;
    return Math.min(max, Math.max(min, num));
}

function formatExpiration(isoStr) {
    if (!isoStr) return '令牌有效期内可反复推流；重置令牌或转移房主将立即吊销旧凭证。';
    const d = new Date(isoStr);
    if (Number.isNaN(d.getTime())) {
        return '令牌有效期内可反复推流；重置令牌或转移房主将立即吊销旧凭证。';
    }
    return `当前凭证有效期至 ${d.toLocaleString()}；重置令牌或转移房主将立即吊销旧凭证。`;
}

export class BroadcastPanel {
    /**
     * @param {object} opts
     * @param {string} opts.roomId
     * @param {import('./capture.js').MediaCaptureManager} opts.capture
     * @param {() => HTMLVideoElement|null} [opts.getStageVideoElement]
     * @param {(settings: object) => Promise<void>} [opts.onStartBrowserLive]
     * @param {(settings: object) => Promise<void>} [opts.onApplyLiveSettings]
     * @param {(source: 'screen'|'camera', settings: object) => Promise<void>} [opts.onSwitchVideoSource]
     * @param {(bps: number) => Promise<void>} [opts.onLiveBitrateChange]
     * @param {(mirrored: boolean) => void} [opts.onMirrorChange]
     * @param {(newName: string) => void} [opts.onRoomNameUpdated]
     * @param {(coverUrl: string|null) => void} [opts.onCoverUpdated]
     * @param {() => Promise<void>} [opts.onForceStopObs]
     */
    constructor(opts = {}) {
        this.roomId = opts.roomId;
        this.capture = opts.capture;
        this.getStageVideoElement = opts.getStageVideoElement || null;
        this.onStartBrowserLive = opts.onStartBrowserLive || null;
        this.onApplyLiveSettings = opts.onApplyLiveSettings || null;
        this.onSwitchVideoSource = opts.onSwitchVideoSource || null;
        this.onLiveBitrateChange = opts.onLiveBitrateChange || null;
        this.onMirrorChange = opts.onMirrorChange || null;
        this.onRoomNameUpdated = opts.onRoomNameUpdated || null;
        this.onCoverUpdated = opts.onCoverUpdated || null;
        this.onForceStopObs = opts.onForceStopObs || null;

        this.isHost = false;
        this.isLive = false;
        this.liveSource = null; // 'browser' | 'obs' | null
        this.activeObsStreamId = null;
        this.activeTab = 'browser';
        this.localMonitor = false; // Always default off on open
        this.micMuted = false;
        this.starting = false;
        this.obsCredsLoaded = false;
        this.bitrateThrottleTimer = null;
        this._previewSessionGen = 0;
        this._videoPreviewSeq = 0;
        this._micPreviewSeq = 0;

        this.prefs = this._loadPrefs();
        this.supportedCodecs = getSupportedVideoCodecs();
        if (
            this.prefs.codec !== 'auto' &&
            this.supportedCodecs.length > 0 &&
            !this.supportedCodecs.includes(this.prefs.codec)
        ) {
            this.prefs.codec = 'auto';
            this._savePrefs();
        }

        this._bindDomElements();
        this.unsubscribers = [];
        this._bindEvents();
        this._populateCodecOptions();
        this._syncFormFromPrefs();
        this.setCover(null);
    }

    _bindDomElements() {
        this.broadcastBtn = document.getElementById('broadcastBtn');
        this.broadcastModal = document.getElementById('broadcastModal');
        this.broadcastModalPanel = document.getElementById('broadcastModalPanel');
        this.closeBroadcastModalBtn = document.getElementById('closeBroadcastModal');
        this.cancelBroadcastModalBtn = document.getElementById('cancelBroadcastModalBtn');
        this.startBroadcastBtn = document.getElementById('startBroadcastBtn');
        this.broadcastFooterStatus = document.getElementById('broadcastFooterStatus');

        this.tabBrowserLive = document.getElementById('tabBrowserLive');
        this.tabObsWhip = document.getElementById('tabObsWhip');
        this.browserLivePanel = document.getElementById('browserLivePanel');
        this.obsWhipPanel = document.getElementById('obsWhipPanel');

        this.broadcastTitleInput = document.getElementById('broadcastTitleInput');
        this.saveBroadcastTitleBtn = document.getElementById('saveBroadcastTitleBtn');
        this.coverPreviewImg = document.getElementById('coverPreviewImg');
        this.coverPreviewPlaceholder = document.getElementById('coverPreviewPlaceholder');
        this.coverFileInput = document.getElementById('coverFileInput');
        this.uploadCoverBtn = document.getElementById('uploadCoverBtn');
        this.captureCoverBtn = document.getElementById('captureCoverBtn');
        this.clearCoverBtn = document.getElementById('clearCoverBtn');

        this.previewVideo = document.getElementById('previewVideo');
        this.previewPlaceholder = document.getElementById('previewPlaceholder');
        this.pickScreenPreviewBtn = document.getElementById('pickScreenPreviewBtn');
        this.repickPreviewBtn = document.getElementById('repickPreviewBtn');
        this.previewMirrorToggle = document.getElementById('previewMirrorToggle');
        this.cameraSelect = document.getElementById('cameraSelect');

        this.micVuPeakLabel = document.getElementById('micVuPeakLabel');
        this.micVuFill = document.getElementById('micVuFill');
        this.localMonitorCheckbox = document.getElementById('localMonitorCheckbox');

        this.sourceCardScreen = document.getElementById('sourceCardScreen');
        this.sourceCardCamera = document.getElementById('sourceCardCamera');

        this.presetGameBtn = document.getElementById('presetGameBtn');
        this.presetCodeBtn = document.getElementById('presetCodeBtn');
        this.presetLiteBtn = document.getElementById('presetLiteBtn');
        this.presetCustomBtn = document.getElementById('presetCustomBtn');

        this.sysAudioCheckbox = document.getElementById('sysAudioCheckbox');
        this.sysGainSlider = document.getElementById('sysGainSlider');
        this.sysGainValue = document.getElementById('sysGainValue');
        this.micAudioCheckbox = document.getElementById('micAudioCheckbox');
        this.micGainSlider = document.getElementById('micGainSlider');
        this.micGainValue = document.getElementById('micGainValue');
        this.micSelect = document.getElementById('micSelect');

        this.advResolutionSelect = document.getElementById('advResolutionSelect');
        this.advFpsSelect = document.getElementById('advFpsSelect');
        this.advBitrateValue = document.getElementById('advBitrateValue');
        this.advBitrateSlider = document.getElementById('advBitrateSlider');
        this.advCodecSelect = document.getElementById('advCodecSelect');
        this.advHintSelect = document.getElementById('advHintSelect');
        this.advAudioModeSelect = document.getElementById('advAudioModeSelect');

        this.transportAutoBtn = document.getElementById('transportAutoBtn');
        this.transportSfuBtn = document.getElementById('transportSfuBtn');
        this.transportP2pBtn = document.getElementById('transportP2pBtn');
        this.p2pLimitValue = document.getElementById('p2pLimitValue');
        this.p2pLimitSlider = document.getElementById('p2pLimitSlider');
        this.uploadEstimateText = document.getElementById('uploadEstimateText');

        this.obsStreamStatusBadge = document.getElementById('obsStreamStatusBadge');
        this.obsForceStopModalBtn = document.getElementById('obsForceStopModalBtn');
        this.resetObsTokenBtn = document.getElementById('resetObsTokenBtn');
        this.obsWhipUrlBlock = document.getElementById('obsWhipUrlBlock');
        this.obsWhipUrlText = document.getElementById('obsWhipUrlText');
        this.obsTokenBlock = document.getElementById('obsTokenBlock');
        this.obsTokenText = document.getElementById('obsTokenText');
        this.obsTokenExpiresText = document.getElementById('obsTokenExpiresText');

        this.liveSwitchSourceBtn = document.getElementById('liveSwitchSourceBtn');
        this.liveMicMuteBtn = document.getElementById('liveMicMuteBtn');
        this.liveBitrateSlider = document.getElementById('liveBitrateSlider');
        this.liveBitrateValue = document.getElementById('liveBitrateValue');
        this.liveOpenSettingsBtn = document.getElementById('liveOpenSettingsBtn');
    }

    _loadPrefs() {
        try {
            const raw = window.localStorage.getItem(PREFS_STORAGE_KEY);
            if (!raw) return { ...DEFAULT_PREFS };
            const parsed = JSON.parse(raw);
            if (!parsed || typeof parsed !== 'object') return { ...DEFAULT_PREFS };
            return {
                source: parsed.source === 'camera' ? 'camera' : 'screen',
                preset: ['game', 'code', 'lite', 'custom'].includes(parsed.preset) ? parsed.preset : 'code',
                res: ['native', '1440p', '1080p', '720p'].includes(parsed.res) ? parsed.res : 'native',
                fps: [60, 30, 24, 15].includes(Number(parsed.fps)) ? Number(parsed.fps) : 30,
                bitrateMbps: clamp(parsed.bitrateMbps, 1.5, 15.0, 4.0),
                codec: ['auto', 'H264', 'VP9', 'AV1'].includes(parsed.codec) ? parsed.codec : 'auto',
                hint: ['motion', 'detail', 'balanced'].includes(parsed.hint) ? parsed.hint : 'detail',
                audioMode: parsed.audioMode === 'music' ? 'music' : 'voice',
                sysAudio: parsed.sysAudio !== undefined ? Boolean(parsed.sysAudio) : true,
                sysGain: clamp(parsed.sysGain, 0, 200, 100),
                micAudio: parsed.micAudio !== undefined ? Boolean(parsed.micAudio) : true,
                micGain: clamp(parsed.micGain, 0, 200, 100),
                transport: ['auto', 'sfu', 'p2p'].includes(parsed.transport) ? parsed.transport : 'auto',
                p2pLimit: clamp(parsed.p2pLimit, 1, 6, 3),
                cameraDeviceId: typeof parsed.cameraDeviceId === 'string' ? parsed.cameraDeviceId : '',
                micDeviceId: typeof parsed.micDeviceId === 'string' ? parsed.micDeviceId : '',
                mirrorPreview: Boolean(parsed.mirrorPreview),
            };
        } catch {
            return { ...DEFAULT_PREFS };
        }
    }

    _savePrefs() {
        try {
            window.localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify(this.prefs));
        } catch {
            // Ignore localStorage quota/privacy restrictions.
        }
    }

    _populateCodecOptions() {
        if (!this.advCodecSelect) return;
        for (const opt of this.advCodecSelect.options) {
            const val = opt.value;
            const base = CODEC_LABELS[val] || val;
            if (val === 'auto' || this.supportedCodecs.length === 0 || this.supportedCodecs.includes(val)) {
                opt.disabled = false;
                opt.textContent = base;
            } else {
                opt.disabled = true;
                opt.textContent = `${base} (不支持)`;
            }
        }
    }

    _syncFormFromPrefs() {
        const isCamera = this.prefs.source === 'camera';
        this.sourceCardScreen?.classList.toggle('broadcast-option-active', !isCamera);
        this.sourceCardCamera?.classList.toggle('broadcast-option-active', isCamera);
        this.cameraSelect?.classList.toggle('hidden', !isCamera);
        this.pickScreenPreviewBtn?.classList.toggle('hidden', isCamera);

        const presetMap = {
            game: this.presetGameBtn,
            code: this.presetCodeBtn,
            lite: this.presetLiteBtn,
            custom: this.presetCustomBtn,
        };
        for (const [key, btn] of Object.entries(presetMap)) {
            btn?.classList.toggle('broadcast-option-active', this.prefs.preset === key);
        }

        if (this.advResolutionSelect) this.advResolutionSelect.value = this.prefs.res;
        if (this.advFpsSelect) this.advFpsSelect.value = String(this.prefs.fps);

        const kbps = Math.round(this.prefs.bitrateMbps * 1000);
        if (this.advBitrateSlider) this.advBitrateSlider.value = String(kbps);
        if (this.advBitrateValue) this.advBitrateValue.textContent = `${this.prefs.bitrateMbps.toFixed(1)} Mbps`;
        if (this.liveBitrateSlider) this.liveBitrateSlider.value = String(kbps);
        if (this.liveBitrateValue) this.liveBitrateValue.textContent = `${this.prefs.bitrateMbps.toFixed(1)} Mbps`;

        if (this.advCodecSelect) this.advCodecSelect.value = this.prefs.codec;
        if (this.advHintSelect) this.advHintSelect.value = this.prefs.hint;
        if (this.advAudioModeSelect) this.advAudioModeSelect.value = this.prefs.audioMode;

        if (this.sysAudioCheckbox) this.sysAudioCheckbox.checked = Boolean(this.prefs.sysAudio);
        if (this.sysGainSlider) this.sysGainSlider.value = String(this.prefs.sysGain);
        if (this.sysGainValue) this.sysGainValue.textContent = `${this.prefs.sysGain}%`;

        if (this.micAudioCheckbox) this.micAudioCheckbox.checked = Boolean(this.prefs.micAudio);
        if (this.micGainSlider) this.micGainSlider.value = String(this.prefs.micGain);
        if (this.micGainValue) this.micGainValue.textContent = `${this.prefs.micGain}%`;

        if (this.previewMirrorToggle) this.previewMirrorToggle.checked = Boolean(this.prefs.mirrorPreview);
        this.previewVideo?.classList.toggle(
            'mirror-video',
            this.prefs.source === 'camera' && Boolean(this.prefs.mirrorPreview),
        );
        if (this.localMonitorCheckbox) this.localMonitorCheckbox.checked = Boolean(this.localMonitor);

        this._syncTransportUI();
    }

    _syncTransportUI() {
        const transportMap = {
            auto: this.transportAutoBtn,
            sfu: this.transportSfuBtn,
            p2p: this.transportP2pBtn,
        };
        for (const [mode, btn] of Object.entries(transportMap)) {
            const active = this.prefs.transport === mode;
            btn?.classList.toggle('transport-pill-active', active);
            btn?.classList.toggle('text-[var(--text-secondary)]', !active);
        }

        if (this.p2pLimitSlider) {
            this.p2pLimitSlider.value = String(this.prefs.p2pLimit);
            this.p2pLimitSlider.disabled = this.prefs.transport !== 'auto';
            this.p2pLimitSlider.classList.toggle('opacity-50', this.prefs.transport !== 'auto');
        }
        if (this.p2pLimitValue) {
            this.p2pLimitValue.textContent = `${this.prefs.p2pLimit} 人`;
        }

        if (this.uploadEstimateText) {
            if (this.prefs.transport === 'auto') {
                const peak = (this.prefs.bitrateMbps * this.prefs.p2pLimit).toFixed(1);
                this.uploadEstimateText.textContent =
                    `超过上限或任意观众直连失败时自动无缝切换至 SFU（预计 P2P 上行峰值约 ${peak} Mbps）`;
            } else if (this.prefs.transport === 'sfu') {
                this.uploadEstimateText.textContent =
                    `强制经由 SFU（live777）中继分发，上行恒定约 ${this.prefs.bitrateMbps.toFixed(1)} Mbps`;
            } else {
                const peak = (this.prefs.bitrateMbps * 3).toFixed(1);
                this.uploadEstimateText.textContent =
                    `仅 P2P 直连，不自动切换 SFU（如 3 人观看预计上行约 ${peak} Mbps，弱网观众可能无法连接）`;
            }
        }
    }

    _syncLiveMix() {
        this.capture?.setAudioMix({
            systemEnabled: this.prefs.sysAudio,
            systemGain: this.prefs.sysGain / 100,
            micEnabled: this.prefs.micAudio,
            micGain: this.prefs.micGain / 100,
            micMuted: this.micMuted,
            localMonitor: this.localMonitor,
        });
    }

    _syncLiveMicButtonUI() {
        if (!this.liveMicMuteBtn) return;
        const icon = this.liveMicMuteBtn.querySelector('i');
        const span = this.liveMicMuteBtn.querySelector('span');
        this.liveMicMuteBtn.classList.toggle('bg-red-600/85', this.micMuted);
        this.liveMicMuteBtn.classList.toggle('bg-white/10', !this.micMuted);
        if (icon) {
            icon.className = this.micMuted ? 'fas fa-microphone-slash' : 'fas fa-microphone';
        }
        if (span) {
            span.textContent = this.micMuted ? '取消静音' : '麦克风静音';
        }
    }

    _syncFooterButtons() {
        const isObsTab = this.activeTab === 'obs';
        const isLiveBrowser = this.isLive && this.liveSource === 'browser';

        if (this.startBroadcastBtn) {
            this.startBroadcastBtn.classList.toggle('hidden', isObsTab);
            const span = this.startBroadcastBtn.querySelector('span');
            if (span && !this.starting) {
                span.textContent = isLiveBrowser ? '应用设置' : '开始直播';
            }
        }
        if (this.cancelBroadcastModalBtn) {
            this.cancelBroadcastModalBtn.textContent = isLiveBrowser || isObsTab ? '关闭' : '取消';
        }
        if (this.broadcastFooterStatus) {
            if (isObsTab) {
                this.broadcastFooterStatus.textContent = 'OBS 推流由外部客户端直接连接，关闭面板不影响推流';
            } else if (isLiveBrowser) {
                this.broadcastFooterStatus.textContent = '直播进行中：修改传输策略、码率或混音将实时生效';
            } else {
                this.broadcastFooterStatus.textContent = '未开播关闭弹窗将自动释放摄像头与麦克风设备';
            }
        }
    }

    _bindEvents() {
        const listen = (el, event, handler) => {
            if (!el) return;
            el.addEventListener(event, handler);
            this.unsubscribers.push(() => el.removeEventListener(event, handler));
        };

        listen(this.broadcastBtn, 'click', () => this.open(this.liveSource === 'obs' ? 'obs' : 'browser'));
        listen(this.liveOpenSettingsBtn, 'click', () => this.open('browser'));
        listen(this.closeBroadcastModalBtn, 'click', () => this.close());
        listen(this.cancelBroadcastModalBtn, 'click', () => this.close());
        listen(this.broadcastModal, 'click', (e) => {
            if (e.target === this.broadcastModal) this.close();
        });
        listen(document, 'keydown', (e) => {
            if (e.key === 'Escape' && this.isOpen()) {
                this.close();
            }
        });

        // Clipboard image paste (Ctrl+V) inside open broadcast modal
        listen(document, 'paste', async (e) => {
            if (!this.isOpen() || !this.isHost) return;
            const items = e.clipboardData?.items;
            if (!items) return;
            for (const item of items) {
                if (item.type && item.type.startsWith('image/')) {
                    const file = item.getAsFile();
                    if (file) {
                        e.preventDefault();
                        await this._handleCoverUploadFile(file);
                        return;
                    }
                }
            }
        });

        listen(this.tabBrowserLive, 'click', () => this.setActiveTab('browser'));
        listen(this.tabObsWhip, 'click', () => this.setActiveTab('obs'));

        // Title save
        listen(this.saveBroadcastTitleBtn, 'click', () => this._handleSaveTitle());
        listen(this.broadcastTitleInput, 'keydown', (e) => {
            if (e.key === 'Enter' && !e.isComposing) {
                e.preventDefault();
                this._handleSaveTitle();
            }
        });

        // Cover actions
        listen(this.uploadCoverBtn, 'click', () => this.coverFileInput?.click());
        listen(this.coverFileInput, 'change', async () => {
            const file = this.coverFileInput?.files?.[0];
            if (file) {
                await this._handleCoverUploadFile(file);
                this.coverFileInput.value = '';
            }
        });
        listen(this.captureCoverBtn, 'click', () => this._handleCaptureCoverFrame());
        listen(this.clearCoverBtn, 'click', () => this._handleClearCover());

        // Source cards & preview pickers
        listen(this.sourceCardScreen, 'click', () => this._selectSource('screen'));
        listen(this.sourceCardCamera, 'click', () => this._selectSource('camera'));
        listen(this.pickScreenPreviewBtn, 'click', () => this._pickOrSwitchScreen());
        listen(this.repickPreviewBtn, 'click', () => {
            if (this.prefs.source === 'camera') {
                this._refreshCameraPreviewOrSwitch();
            } else {
                this._pickOrSwitchScreen();
            }
        });

        listen(this.previewMirrorToggle, 'change', () => {
            this.prefs.mirrorPreview = Boolean(this.previewMirrorToggle?.checked);
            this._savePrefs();
            this.previewVideo?.classList.toggle(
                'mirror-video',
                this.prefs.source === 'camera' && Boolean(this.prefs.mirrorPreview),
            );
            this.onMirrorChange?.(this.prefs.mirrorPreview);
        });

        listen(this.cameraSelect, 'change', async () => {
            this.prefs.cameraDeviceId = this.cameraSelect?.value || '';
            this._savePrefs();
            if (this.prefs.source === 'camera') {
                await this._refreshCameraPreviewOrSwitch();
            }
        });

        listen(this.micSelect, 'change', async () => {
            this.prefs.micDeviceId = this.micSelect?.value || '';
            this._savePrefs();
            if (this.prefs.micAudio) {
                await this._startMicSafely();
            }
        });

        listen(this.localMonitorCheckbox, 'change', () => {
            this.localMonitor = Boolean(this.localMonitorCheckbox?.checked);
            this._syncLiveMix();
        });

        // Presets
        listen(this.presetGameBtn, 'click', () => this._applyPreset('game'));
        listen(this.presetCodeBtn, 'click', () => this._applyPreset('code'));
        listen(this.presetLiteBtn, 'click', () => this._applyPreset('lite'));
        listen(this.presetCustomBtn, 'click', () => {
            this.prefs.preset = 'custom';
            this._savePrefs();
            this._syncFormFromPrefs();
        });

        // Audio mixer
        listen(this.sysAudioCheckbox, 'change', () => {
            this.prefs.sysAudio = Boolean(this.sysAudioCheckbox?.checked);
            this._savePrefs();
            this._syncLiveMix();
        });
        listen(this.sysGainSlider, 'input', () => {
            this.prefs.sysGain = clamp(this.sysGainSlider?.value, 0, 200, 100);
            if (this.sysGainValue) this.sysGainValue.textContent = `${this.prefs.sysGain}%`;
            this._savePrefs();
            this._syncLiveMix();
        });
        listen(this.micAudioCheckbox, 'change', async () => {
            this.prefs.micAudio = Boolean(this.micAudioCheckbox?.checked);
            this._savePrefs();
            if (this.prefs.micAudio) {
                await this._startMicSafely();
            } else {
                this._micPreviewSeq += 1;
                if (!this.capture?.isBroadcasting) {
                    this.capture?.stopMicPreview();
                }
            }
            this._syncLiveMix();
        });
        listen(this.micGainSlider, 'input', () => {
            this.prefs.micGain = clamp(this.micGainSlider?.value, 0, 200, 100);
            if (this.micGainValue) this.micGainValue.textContent = `${this.prefs.micGain}%`;
            this._savePrefs();
            this._syncLiveMix();
        });

        // Advanced encoding settings
        listen(this.advResolutionSelect, 'change', () => {
            this.prefs.res = this.advResolutionSelect?.value || 'native';
            this.prefs.preset = 'custom';
            this._savePrefs();
            this._syncFormFromPrefs();
        });
        listen(this.advFpsSelect, 'change', () => {
            this.prefs.fps = Number(this.advFpsSelect?.value) || 30;
            this.prefs.preset = 'custom';
            this._savePrefs();
            this._syncFormFromPrefs();
        });
        listen(this.advBitrateSlider, 'input', () => {
            const kbps = clamp(this.advBitrateSlider?.value, 1500, 15000, 4000);
            this.prefs.bitrateMbps = Number((kbps / 1000).toFixed(1));
            this.prefs.preset = 'custom';
            this._savePrefs();
            this._syncFormFromPrefs();
            this._notifyLiveBitrate(kbps * 1000, false);
        });
        listen(this.advBitrateSlider, 'change', () => {
            const kbps = clamp(this.advBitrateSlider?.value, 1500, 15000, 4000);
            this._notifyLiveBitrate(kbps * 1000, true);
        });
        listen(this.advCodecSelect, 'change', () => {
            this.prefs.codec = this.advCodecSelect?.value || 'auto';
            this._savePrefs();
        });
        listen(this.advHintSelect, 'change', () => {
            this.prefs.hint = this.advHintSelect?.value || 'detail';
            this.prefs.preset = 'custom';
            this._savePrefs();
            this._syncFormFromPrefs();
        });
        listen(this.advAudioModeSelect, 'change', async () => {
            this.prefs.audioMode = this.advAudioModeSelect?.value === 'music' ? 'music' : 'voice';
            this._savePrefs();
            if (this.prefs.micAudio) {
                await this._startMicSafely();
            }
        });

        // Transport mode
        listen(this.transportAutoBtn, 'click', () => this._setTransport('auto'));
        listen(this.transportSfuBtn, 'click', () => this._setTransport('sfu'));
        listen(this.transportP2pBtn, 'click', () => this._setTransport('p2p'));
        listen(this.p2pLimitSlider, 'input', () => {
            this.prefs.p2pLimit = clamp(this.p2pLimitSlider?.value, 1, 6, 3);
            this._savePrefs();
            this._syncTransportUI();
        });

        // Primary start / apply button
        listen(this.startBroadcastBtn, 'click', () => this._handleStartOrApply());

        // OBS tab controls
        listen(this.resetObsTokenBtn, 'click', () => this._handleResetObsToken());
        listen(this.obsForceStopModalBtn, 'click', async () => {
            if (!this.onForceStopObs) return;
            if (this.obsForceStopModalBtn) this.obsForceStopModalBtn.disabled = true;
            try {
                await this.onForceStopObs();
            } finally {
                if (this.obsForceStopModalBtn) this.obsForceStopModalBtn.disabled = false;
            }
        });

        // Host live bar controls
        listen(this.liveSwitchSourceBtn, 'click', async () => {
            if (!this.isLive || this.liveSource !== 'browser') return;
            // `#hostLiveBar` "无缝切换画面" intentionally re-picks a screen/window (`getDisplayMedia`)
            // so hosts never accidentally expose their webcam when switching windows (switching to
            // camera happens explicitly inside the live settings modal).
            const targetSource = 'screen';
            await this._switchLiveSource(targetSource);
        });
        listen(this.liveMicMuteBtn, 'click', () => {
            this.micMuted = !this.micMuted;
            this._syncLiveMix();
            this._syncLiveMicButtonUI();
        });
        listen(this.liveBitrateSlider, 'input', () => {
            const kbps = clamp(this.liveBitrateSlider?.value, 1500, 15000, 4000);
            this.prefs.bitrateMbps = Number((kbps / 1000).toFixed(1));
            this.prefs.preset = 'custom';
            this._savePrefs();
            this._syncFormFromPrefs();
            this._notifyLiveBitrate(kbps * 1000, false);
        });
        listen(this.liveBitrateSlider, 'change', () => {
            const kbps = clamp(this.liveBitrateSlider?.value, 1500, 15000, 4000);
            this._notifyLiveBitrate(kbps * 1000, true);
        });
    }

    _notifyLiveBitrate(bps, immediate) {
        if (!this.isLive || this.liveSource !== 'browser' || !this.onLiveBitrateChange) return;
        if (this.bitrateThrottleTimer !== null) {
            clearTimeout(this.bitrateThrottleTimer);
            this.bitrateThrottleTimer = null;
        }
        if (immediate) {
            Promise.resolve(this.onLiveBitrateChange(bps)).catch(() => {});
            return;
        }
        this.bitrateThrottleTimer = window.setTimeout(() => {
            this.bitrateThrottleTimer = null;
            Promise.resolve(this.onLiveBitrateChange(bps)).catch(() => {});
        }, 120);
    }

    _applyPreset(name) {
        const preset = SCENE_PRESETS[name];
        if (!preset) return;
        this.prefs.preset = name;
        this.prefs.res = preset.res;
        this.prefs.fps = preset.fps;
        this.prefs.bitrateMbps = preset.bitrateMbps;
        this.prefs.hint = preset.hint;
        this._savePrefs();
        this._syncFormFromPrefs();
        if (this.isLive && this.liveSource === 'browser') {
            this._notifyLiveBitrate(Math.round(this.prefs.bitrateMbps * 1000 * 1000), true);
        }
    }

    _setTransport(mode) {
        this.prefs.transport = mode;
        this._savePrefs();
        this._syncTransportUI();
    }

    async _refreshDeviceLists() {
        if (!this.capture) return;
        try {
            const { cameras, mics } = await this.capture.listDevices();
            if (this.cameraSelect) {
                const prevCam = this.prefs.cameraDeviceId || '';
                this.cameraSelect.replaceChildren();
                const defOpt = document.createElement('option');
                defOpt.value = '';
                defOpt.textContent = '默认摄像头';
                this.cameraSelect.appendChild(defOpt);
                for (const cam of cameras) {
                    const opt = document.createElement('option');
                    opt.value = cam.deviceId;
                    opt.textContent = cam.label;
                    this.cameraSelect.appendChild(opt);
                }
                if (cameras.some((c) => c.deviceId === prevCam)) {
                    this.cameraSelect.value = prevCam;
                } else {
                    this.cameraSelect.value = '';
                }
            }
            if (this.micSelect) {
                const prevMic = this.prefs.micDeviceId || '';
                this.micSelect.replaceChildren();
                const defOpt = document.createElement('option');
                defOpt.value = '';
                defOpt.textContent = '默认麦克风';
                this.micSelect.appendChild(defOpt);
                for (const mic of mics) {
                    const opt = document.createElement('option');
                    opt.value = mic.deviceId;
                    opt.textContent = mic.label;
                    this.micSelect.appendChild(opt);
                }
                if (mics.some((m) => m.deviceId === prevMic)) {
                    this.micSelect.value = prevMic;
                } else {
                    this.micSelect.value = '';
                }
            }
        } catch (err) {
            console.warn('[broadcast-panel] enumerateDevices failed:', err);
        }
    }

    _setPreviewStream(stream) {
        if (!this.previewVideo) return;
        if (stream) {
            this.previewVideo.srcObject = stream;
            this.previewVideo.muted = true;
            this.previewVideo.play().catch(() => {});
            this.previewPlaceholder?.classList.add('hidden');
            this.repickPreviewBtn?.classList.remove('hidden');
            this.pickScreenPreviewBtn?.classList.add('hidden');
        } else {
            this.previewVideo.srcObject = null;
            this.previewPlaceholder?.classList.remove('hidden');
            this.repickPreviewBtn?.classList.add('hidden');
            this.pickScreenPreviewBtn?.classList.toggle('hidden', this.prefs.source === 'camera');
        }
    }

    _isPreviewSessionValid(sessionGen) {
        return Boolean(
            this.isOpen() &&
            this.activeTab === 'browser' &&
            sessionGen === this._previewSessionGen
        );
    }

    async _releaseStalePreview({ sessionGen, stopVideo = false, stopMic = false, acquiredStream = null } = {}) {
        if (this.capture?.isBroadcasting) return;

        // Only tear down the entire preview if the modal is closed or off the browser tab
        // (never clobber a newer reopened preview session when an older sessionGen resolves late).
        if (!this.isOpen() || this.activeTab !== 'browser') {
            await this.capture?.stopPreviewOnly();
            this._setPreviewStream(null);
            return;
        }

        const stopStreamTracks = (stream) => {
            if (!stream) return;
            for (const track of stream.getTracks()) {
                try {
                    track.stop();
                } catch {
                    // ignore already-stopped track
                }
            }
        };

        if (stopVideo) {
            if (acquiredStream && this.capture?.getPreviewVideoStream() === acquiredStream) {
                this.capture.stopPreviewVideo();
                this._setPreviewStream(null);
            } else if (!acquiredStream && sessionGen === this._previewSessionGen) {
                this.capture?.stopPreviewVideo();
                this._setPreviewStream(null);
            } else {
                stopStreamTracks(acquiredStream);
            }
        }
        if (stopMic) {
            if (acquiredStream && this.capture?.micStream === acquiredStream) {
                this.capture.stopMicPreview();
            } else if (!acquiredStream && sessionGen === this._previewSessionGen) {
                this.capture?.stopMicPreview();
            } else {
                stopStreamTracks(acquiredStream);
            }
        }
    }

    async _startMicSafely() {
        if (!this.capture || !this.prefs.micAudio) return;
        const isLive = Boolean(this.capture.isBroadcasting);
        const sessionGen = this._previewSessionGen;
        const micSeq = ++this._micPreviewSeq;
        try {
            const stream = await this.capture.startMicPreview({
                deviceId: this.prefs.micDeviceId,
                audioMode: this.prefs.audioMode,
                gain: this.prefs.micGain / 100,
                localMonitor: this.localMonitor,
            });
            if (!stream) return;
            const stale = isLive
                ? (micSeq !== this._micPreviewSeq || !this.prefs.micAudio)
                : (!this._isPreviewSessionValid(sessionGen) || micSeq !== this._micPreviewSeq || !this.prefs.micAudio);
            if (stale) {
                if (isLive && this.capture.micStream === stream) {
                    this.capture.stopMicPreview();
                } else {
                    await this._releaseStalePreview({ sessionGen, stopMic: true, acquiredStream: stream });
                }
                return;
            }
            await this._refreshDeviceLists();
            const staleAfterList = isLive
                ? (micSeq !== this._micPreviewSeq || !this.prefs.micAudio)
                : (!this._isPreviewSessionValid(sessionGen) || micSeq !== this._micPreviewSeq || !this.prefs.micAudio);
            if (staleAfterList) {
                if (isLive && this.capture.micStream === stream) {
                    this.capture.stopMicPreview();
                } else {
                    await this._releaseStalePreview({ sessionGen, stopMic: true, acquiredStream: stream });
                }
            }
        } catch (err) {
            console.warn('[broadcast-panel] mic preview unavailable:', err);
        }
    }

    async _selectSource(source) {
        const changed = this.prefs.source !== source;
        this.prefs.source = source;
        this._savePrefs();
        this._syncFormFromPrefs();

        if (this.isLive && this.liveSource === 'browser') {
            if (changed) {
                await this._switchLiveSource(source);
            }
            return;
        }

        if (source === 'camera') {
            await this._refreshCameraPreviewOrSwitch();
        } else {
            this._videoPreviewSeq += 1;
            this.capture?.stopPreviewVideo();
            this._setPreviewStream(null);
        }
    }

    async _pickOrSwitchScreen() {
        if (this.isLive && this.liveSource === 'browser') {
            await this._switchLiveSource('screen');
            return;
        }
        const sessionGen = this._previewSessionGen;
        const videoSeq = ++this._videoPreviewSeq;
        try {
            const stream = await this.capture.startScreenPreview({
                resolution: this.prefs.res,
                fps: this.prefs.fps,
                systemAudio: this.prefs.sysAudio,
            });
            if (!stream) return;
            if (!this._isPreviewSessionValid(sessionGen) || videoSeq !== this._videoPreviewSeq || this.prefs.source !== 'screen') {
                await this._releaseStalePreview({ sessionGen, stopVideo: true, acquiredStream: stream });
                return;
            }
            this._setPreviewStream(stream);
        } catch (err) {
            if (err?.name !== 'NotAllowedError' && err?.name !== 'AbortError') {
                showErrorToast(`屏幕选择失败: ${err?.message || err}`);
            }
        }
    }

    async _refreshCameraPreviewOrSwitch() {
        if (this.isLive && this.liveSource === 'browser') {
            await this._switchLiveSource('camera');
            return;
        }
        const sessionGen = this._previewSessionGen;
        const videoSeq = ++this._videoPreviewSeq;
        try {
            const stream = await this.capture.startCameraPreview({
                deviceId: this.prefs.cameraDeviceId,
                resolution: this.prefs.res,
                fps: this.prefs.fps,
            });
            if (!stream) return;
            if (!this._isPreviewSessionValid(sessionGen) || videoSeq !== this._videoPreviewSeq || this.prefs.source !== 'camera') {
                await this._releaseStalePreview({ sessionGen, stopVideo: true, acquiredStream: stream });
                return;
            }
            this._setPreviewStream(stream);
            await this._refreshDeviceLists();
            if (!this._isPreviewSessionValid(sessionGen) || videoSeq !== this._videoPreviewSeq || this.prefs.source !== 'camera') {
                await this._releaseStalePreview({ sessionGen, stopVideo: true, acquiredStream: stream });
            }
        } catch (err) {
            if (this._isPreviewSessionValid(sessionGen) && videoSeq === this._videoPreviewSeq) {
                this._setPreviewStream(null);
                showWarningToast(`无法打开摄像头预览: ${err?.message || err}`);
            }
        }
    }

    async _switchLiveSource(targetSource) {
        if (!this.onSwitchVideoSource) return;
        const prevSource = this.prefs.source;
        try {
            const settings = { ...this.getBroadcastSettings(), source: targetSource };
            await this.onSwitchVideoSource(targetSource, settings);
            this.prefs.source = targetSource;
            this._savePrefs();
            this._syncFormFromPrefs();
            this._setPreviewStream(this.capture?.getPreviewVideoStream() || null);
            this.onMirrorChange?.(targetSource === 'camera' && this.prefs.mirrorPreview);
            showSuccessToast('画面源已无缝切换');
        } catch (err) {
            this.prefs.source = prevSource;
            this._savePrefs();
            this._syncFormFromPrefs();
            if (err?.name !== 'NotAllowedError' && err?.name !== 'AbortError') {
                showErrorToast(`切换画面失败: ${err?.message || err}`);
            }
        }
    }

    /**
     * Handle external `ended` event on preview video track (e.g. clicking browser "Stop sharing" while modal is open).
     */
    handlePreviewTrackEnded() {
        if (!this.capture?.isBroadcasting) {
            this._setPreviewStream(null);
        }
    }

    async _handleSaveTitle() {
        if (!this.roomId || !this.broadcastTitleInput) return;
        const newName = this.broadcastTitleInput.value.trim();
        if (!newName) {
            showWarningToast('直播标题不能为空');
            this.broadcastTitleInput.focus();
            return;
        }
        if (newName.length > 50) {
            showWarningToast('直播标题不能超过50个字符');
            return;
        }
        if (this.saveBroadcastTitleBtn) this.saveBroadcastTitleBtn.disabled = true;
        try {
            await updateRoomName(this.roomId, newName);
            showSuccessToast('直播标题已同步更新');
            this.onRoomNameUpdated?.(newName);
        } catch (err) {
            showErrorToast(`更新标题失败: ${err?.message || err}`);
        } finally {
            if (this.saveBroadcastTitleBtn) this.saveBroadcastTitleBtn.disabled = false;
        }
    }

    async _uploadCompressedCover(blob) {
        if (!this.roomId) return;
        const payload = await uploadRoomCover(this.roomId, blob);
        const coverUrl = payload?.cover_url || null;
        this.setCover(coverUrl);
        this.onCoverUpdated?.(coverUrl);
        showSuccessToast('直播间封面已更新');
    }

    async _handleCoverUploadFile(file) {
        try {
            const blob = await compressImageFile(file);
            await this._uploadCompressedCover(blob);
        } catch (err) {
            showErrorToast(`封面上传失败: ${err?.message || err}`);
        }
    }

    async _handleCaptureCoverFrame() {
        const previewHasFrame = Boolean(
            this.previewVideo && this.previewVideo.videoWidth > 0 && this.previewVideo.readyState >= 2,
        );
        const stageVideo = this.getStageVideoElement?.() || null;
        const stageHasFrame = Boolean(
            stageVideo && stageVideo.videoWidth > 0 && stageVideo.readyState >= 2,
        );
        const targetVideo = previewHasFrame ? this.previewVideo : stageHasFrame ? stageVideo : null;
        if (!targetVideo) {
            showWarningToast('请先开启画面预览或开播后再截取封面');
            return;
        }
        try {
            const blob = await captureCoverBlob(targetVideo);
            await this._uploadCompressedCover(blob);
        } catch (err) {
            showErrorToast(`截取封面失败: ${err?.message || err}`);
        }
    }

    async _handleClearCover() {
        if (!this.roomId) return;
        try {
            await deleteRoomCover(this.roomId);
            this.setCover(null);
            this.onCoverUpdated?.(null);
            showSuccessToast('封面已清除');
        } catch (err) {
            showErrorToast(`清除封面失败: ${err?.message || err}`);
        }
    }

    async _loadObsCredentials(forceReload = false) {
        if (!this.roomId || !this.isHost) return;
        if (this.obsCredsLoaded && !forceReload) return;
        if (this.obsWhipUrlText) this.obsWhipUrlText.textContent = '加载中...';
        if (this.obsTokenText) this.obsTokenText.textContent = '加载中...';

        try {
            const creds = await fetchObsCredentials(this.roomId);
            this._applyObsCredentials(creds);
            this.obsCredsLoaded = true;
        } catch (err) {
            if (this.obsWhipUrlText) this.obsWhipUrlText.textContent = '加载失败';
            if (this.obsTokenText) this.obsTokenText.textContent = '加载失败';
            showErrorToast(`获取 OBS 推流凭证失败: ${err?.message || err}`);
        }
    }

    async _handleResetObsToken() {
        if (!this.roomId || !this.isHost) return;
        if (this.resetObsTokenBtn) this.resetObsTokenBtn.disabled = true;
        try {
            const creds = await resetObsCredentials(this.roomId);
            this._applyObsCredentials(creds);
            this.obsCredsLoaded = true;
            showSuccessToast('OBS 推流令牌已重置，旧推流已立即断开');
        } catch (err) {
            showErrorToast(`重置令牌失败: ${err?.message || err}`);
        } finally {
            if (this.resetObsTokenBtn) this.resetObsTokenBtn.disabled = false;
        }
    }

    _applyObsCredentials(creds) {
        if (!creds) return;
        const fullWhipUrl = creds.whip_url
            ? new URL(creds.whip_url, window.location.origin).toString()
            : '';
        if (this.obsWhipUrlText) this.obsWhipUrlText.textContent = fullWhipUrl || '--';
        this.obsWhipUrlBlock?.setAttribute('data-copy', fullWhipUrl);

        if (this.obsTokenText) this.obsTokenText.textContent = creds.bearer_token || '--';
        this.obsTokenBlock?.setAttribute('data-copy', creds.bearer_token || '');

        if (this.obsTokenExpiresText) {
            this.obsTokenExpiresText.textContent = formatExpiration(creds.expires_at);
        }
    }

    async _handleStartOrApply() {
        if (this.starting) return;
        const settings = this.getBroadcastSettings();
        const isLiveBrowser = this.isLive && this.liveSource === 'browser';

        this.starting = true;
        if (this.startBroadcastBtn) {
            this.startBroadcastBtn.disabled = true;
            const span = this.startBroadcastBtn.querySelector('span');
            if (span) span.textContent = isLiveBrowser ? '应用中...' : '正在开播...';
        }

        try {
            if (isLiveBrowser) {
                await this.onApplyLiveSettings?.(settings);
                showSuccessToast('直播参数已更新');
            } else {
                await this.onStartBrowserLive?.(settings);
            }
            this.close();
        } catch (err) {
            if (err?.name !== 'NotAllowedError' && err?.name !== 'AbortError') {
                showErrorToast(`${isLiveBrowser ? '更新设置' : '开始直播'}失败: ${err?.message || err}`);
            } else {
                showWarningToast('已取消画面权限授权');
            }
        } finally {
            this.starting = false;
            if (this.startBroadcastBtn) {
                this.startBroadcastBtn.disabled = false;
            }
            this._syncFooterButtons();
        }
    }

    /**
     * Build the normalized broadcast & encoding configuration object from current panel settings.
     */
    getBroadcastSettings() {
        return {
            source: this.prefs.source,
            preset: this.prefs.preset,
            resolution: this.prefs.res,
            res: this.prefs.res,
            fps: this.prefs.fps,
            bitrateMbps: this.prefs.bitrateMbps,
            maxBitrateBps: Math.round(this.prefs.bitrateMbps * 1000 * 1000),
            codec: this.prefs.codec,
            hint: this.prefs.hint,
            degradationPreference: this.prefs.hint,
            audioMode: this.prefs.audioMode,
            systemEnabled: this.prefs.sysAudio,
            systemGain: this.prefs.sysGain / 100,
            micEnabled: this.prefs.micAudio,
            micGain: this.prefs.micGain / 100,
            micMuted: this.micMuted,
            localMonitor: this.localMonitor,
            transport: this.prefs.transport,
            p2pLimit: this.prefs.p2pLimit,
            cameraDeviceId: this.prefs.cameraDeviceId,
            micDeviceId: this.prefs.micDeviceId,
            mirrorPreview: this.prefs.mirrorPreview,
        };
    }

    /**
     * Return encoding options formatted for `P2pHostManager` / `WhipPublisher`.
     */
    getEncodingOpts() {
        return {
            codec: this.prefs.codec,
            maxBitrateBps: Math.round(this.prefs.bitrateMbps * 1000 * 1000),
            degradationPreference: this.prefs.hint,
        };
    }

    /**
     * Check whether the Broadcast Console modal is currently open.
     * @returns {boolean}
     */
    isOpen() {
        return Boolean(this.broadcastModal && !this.broadcastModal.classList.contains('hidden'));
    }

    /**
     * Switch active tab (`'browser'` or `'obs'`).
     * @param {'browser'|'obs'} tab
     */
    setActiveTab(tab, { resumePreview = true } = {}) {
        const isBrowser = tab !== 'obs';
        const changed = this.activeTab !== (isBrowser ? 'browser' : 'obs');
        this.activeTab = isBrowser ? 'browser' : 'obs';

        this.tabBrowserLive?.classList.toggle('tab-active', isBrowser);
        this.tabBrowserLive?.classList.toggle('text-[var(--text-secondary)]', !isBrowser);
        this.tabBrowserLive?.setAttribute('aria-selected', String(isBrowser));

        this.tabObsWhip?.classList.toggle('tab-active', !isBrowser);
        this.tabObsWhip?.classList.toggle('text-[var(--text-secondary)]', isBrowser);
        this.tabObsWhip?.setAttribute('aria-selected', String(!isBrowser));

        this.browserLivePanel?.classList.toggle('hidden', !isBrowser);
        this.obsWhipPanel?.classList.toggle('hidden', isBrowser);
        this._syncFooterButtons();

        if (!isBrowser) {
            if (changed) {
                this._previewSessionGen += 1;
                this._videoPreviewSeq += 1;
                this._micPreviewSeq += 1;
                if (!this.capture?.isBroadcasting) {
                    this.capture?.stopPreviewOnly();
                    this._setPreviewStream(null);
                }
            }
            if (this.isOpen()) {
                this._loadObsCredentials();
            }
        } else if (resumePreview && changed && this.isOpen() && !this.capture?.isBroadcasting) {
            this._previewSessionGen += 1;
            this._attachVuCallback();
            if (this.prefs.source === 'camera') {
                this._refreshCameraPreviewOrSwitch();
            }
            if (this.prefs.micAudio) {
                this._startMicSafely();
            }
        }
    }

    _attachVuCallback() {
        this.capture?.attachVuMeter((level) => {
            const pct = Math.min(100, Math.max(0, Math.round(level * 100)));
            if (this.micVuFill) {
                this.micVuFill.style.width = `${pct}%`;
                this.micVuFill.classList.toggle('bg-red-500', pct >= 85);
                this.micVuFill.classList.toggle('bg-emerald-500', pct < 85);
            }
            if (this.micVuPeakLabel) {
                this.micVuPeakLabel.textContent = `${pct}%`;
            }
        });
    }

    /**
     * Open the Broadcast Console modal and start device previews as needed.
     * @param {'browser'|'obs'} [initialTab='browser']
     */
    async open(initialTab = 'browser') {
        if (!this.broadcastModal || !this.isHost) return;

        const sessionGen = ++this._previewSessionGen;

        // Default ear-monitor off every time modal opens unless actively broadcasting with it on.
        if (!this.capture?.isBroadcasting) {
            this.localMonitor = false;
            this.micMuted = false;
            this._syncLiveMicButtonUI();
        }
        this._syncFormFromPrefs();

        this.broadcastModal.classList.remove('hidden');
        this.broadcastModalPanel?.classList.remove('modal-animate-out');
        this.broadcastModalPanel?.classList.add('modal-animate-in');
        document.body.classList.add('overflow-hidden');

        this.setActiveTab(initialTab, { resumePreview: false });
        this._syncFooterButtons();

        if (this.activeTab === 'browser') {
            this._attachVuCallback();
        }

        if (this.capture?.isBroadcasting) {
            this._setPreviewStream(this.capture.getPreviewVideoStream());
            await this._refreshDeviceLists();
            return;
        }

        await this._refreshDeviceLists();
        if (this.activeTab !== 'browser') {
            return;
        }
        if (!this._isPreviewSessionValid(sessionGen)) {
            if (!this.isOpen() && !this.capture?.isBroadcasting) {
                await this.capture?.stopPreviewOnly();
            }
            return;
        }

        if (this.prefs.source === 'camera') {
            await this._refreshCameraPreviewOrSwitch();
            if (!this._isPreviewSessionValid(sessionGen)) {
                return;
            }
        } else {
            this._setPreviewStream(this.capture?.getPreviewVideoStream() || null);
        }

        if (this.prefs.micAudio && this._isPreviewSessionValid(sessionGen)) {
            await this._startMicSafely();
        }
    }

    /**
     * Close the Broadcast Console modal and automatically release preview-only media tracks.
     */
    async close() {
        this._previewSessionGen += 1;
        this._videoPreviewSeq += 1;
        this._micPreviewSeq += 1;

        if (this.broadcastModal && !this.broadcastModal.classList.contains('hidden')) {
            this.broadcastModal.classList.add('hidden');
            this.broadcastModalPanel?.classList.remove('modal-animate-in');
            document.body.classList.remove('overflow-hidden');
        }
        if (this.previewVideo) {
            this.previewVideo.srcObject = null;
        }
        if (this.micVuFill) {
            this.micVuFill.style.width = '0%';
        }
        if (this.micVuPeakLabel) {
            this.micVuPeakLabel.textContent = '0%';
        }
        await this.capture?.stopPreviewOnly();
    }

    /**
     * Update whether the current user is the room host; closes panel and invalidates cached OBS token if demoted.
     * @param {boolean} isHost
     */
    setHostStatus(isHost) {
        const next = Boolean(isHost);
        if (this.isHost !== next) {
            this.obsCredsLoaded = false;
        }
        this.isHost = next;
        if (!this.isHost && this.isOpen()) {
            this.close();
        }
    }

    /**
     * Sync room title into `#broadcastTitleInput` unless actively edited by the user.
     * @param {string} name
     */
    setRoomName(name) {
        if (
            this.broadcastTitleInput &&
            document.activeElement !== this.broadcastTitleInput &&
            this.broadcastTitleInput.value !== (name || '')
        ) {
            this.broadcastTitleInput.value = name || '';
        }
    }

    /**
     * Sync modal cover preview image.
     * @param {string|null} coverUrl
     */
    setCover(coverUrl) {
        if (coverUrl) {
            if (this.coverPreviewImg) {
                this.coverPreviewImg.src = coverUrl;
                this.coverPreviewImg.classList.remove('hidden');
            }
            this.coverPreviewPlaceholder?.classList.add('hidden');
        } else {
            if (this.coverPreviewImg) {
                this.coverPreviewImg.removeAttribute('src');
                this.coverPreviewImg.classList.add('hidden');
            }
            this.coverPreviewPlaceholder?.classList.remove('hidden');
        }
    }

    /**
     * Update live broadcast state (`browser` vs `obs` vs offline).
     * @param {boolean} isLive
     * @param {'browser'|'obs'|null} [source=null]
     */
    setLiveState(isLive, source = null) {
        this.isLive = Boolean(isLive);
        this.liveSource = this.isLive ? source : null;
        if (!this.isLive) {
            this.micMuted = false;
            this._syncLiveMicButtonUI();
        }
        this._syncFooterButtons();
    }

    /**
     * Update OBS WHIP stream status badge and modal force-stop button.
     * @param {boolean} active
     * @param {string|null} [streamId=null]
     */
    setObsLiveState(active, streamId = null) {
        const isObs = Boolean(active);
        this.activeObsStreamId = isObs ? streamId : null;
        if (this.obsStreamStatusBadge) {
            this.obsStreamStatusBadge.textContent = isObs ? '正在推流中 (SFU)' : '未推流';
            this.obsStreamStatusBadge.classList.toggle('bg-emerald-500/20', isObs);
            this.obsStreamStatusBadge.classList.toggle('text-emerald-400', isObs);
            this.obsStreamStatusBadge.classList.toggle('bg-gray-200', !isObs);
            this.obsStreamStatusBadge.classList.toggle('dark:bg-neutral-800', !isObs);
            this.obsStreamStatusBadge.classList.toggle('text-[var(--text-secondary)]', !isObs);
        }
        this.obsForceStopModalBtn?.classList.toggle('hidden', !isObs);
    }

    /**
     * Clean up timers and event listeners on teardown.
     */
    destroy() {
        if (this.bitrateThrottleTimer !== null) {
            clearTimeout(this.bitrateThrottleTimer);
            this.bitrateThrottleTimer = null;
        }
        for (const unsub of this.unsubscribers) {
            try {
                unsub();
            } catch {
                // ignore
            }
        }
        this.unsubscribers = [];
    }
}
