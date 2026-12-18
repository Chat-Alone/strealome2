/**
 * StagePlayer manages the 4 video stage modes (`offline`, `browser-host`, `obs-host`, `viewer`),
 * Make-Before-Break `srcObject` swapping, live status capsule & stats popover, duration clock,
 * cover backdrop, and player audio/PiP/fullscreen controls.
 */

import { formatTime, hideToast, showErrorToast, showToast } from './chat.js';

function formatBitrateKbps(kbps) {
    const num = Number(kbps);
    if (!Number.isFinite(num) || num < 0) return '--';
    if (num >= 1000) {
        return `${(num / 1000).toFixed(1)} Mbps`;
    }
    return `${Math.round(num)} kbps`;
}

export class StagePlayer {
    /**
     * @param {object} [options]
     * @param {() => void} [options.onStartLiveClick]
     */
    constructor(options = {}) {
        this.onStartLiveClick = typeof options.onStartLiveClick === 'function' ? options.onStartLiveClick : null;

        this.streamContainer = document.querySelector('.stream-container');
        this.streamPlayerEl = document.getElementById('streamPlayer');
        this.offlineCoverBackdrop = document.getElementById('offlineCoverBackdrop');
        this.offlineCoverImg = document.getElementById('offlineCoverImg');
        this.localPreviewTag = document.getElementById('localPreviewTag');
        this.offlineOverlay = document.getElementById('offlineOverlay');
        this.offlineRoomTitle = document.getElementById('offlineRoomTitle');
        this.offlineStartLiveBtn = document.getElementById('offlineStartLiveBtn');

        this.obsStageCard = document.getElementById('obsStageCard');
        this.obsStageHint = document.getElementById('obsStageHint');
        this.obsPreviewToggleBtn = document.getElementById('obsPreviewToggleBtn');
        this.obsForceStopBtn = document.getElementById('obsForceStopBtn');

        this.liveStatusCapsule = document.getElementById('liveStatusCapsule');
        this.liveCapsuleDot = document.getElementById('liveCapsuleDot');
        this.liveCapsuleMode = document.getElementById('liveCapsuleMode');
        this.liveCapsuleBitrate = document.getElementById('liveCapsuleBitrate');
        this.statsPopover = document.getElementById('statsPopover');
        this.statSource = document.getElementById('statSource');
        this.statPath = document.getElementById('statPath');
        this.statCodec = document.getElementById('statCodec');
        this.statResolution = document.getElementById('statResolution');
        this.statBitrate = document.getElementById('statBitrate');
        this.statRtt = document.getElementById('statRtt');

        this.hostLiveBar = document.getElementById('hostLiveBar');
        this.muteBtn = document.getElementById('muteBtn');
        this.volumeSlider = document.getElementById('volumeSlider');
        this.streamDurationEl = document.getElementById('streamDuration');
        this.pipBtn = document.getElementById('pipBtn');
        this.fullscreenBtn = document.getElementById('fullscreenBtn');
        this.headerLiveBadge = document.getElementById('headerLiveBadge');

        this.mode = 'offline';
        this.coverUrl = null;
        this.startedAtMs = null;
        this.durationTimerId = null;

        this.obsPreviewActive = false;
        this.obsCallbacks = { onTogglePreview: null, onForceStop: null };
        this.obsActionBusy = false;

        this.videoEl = this._ensureVideoElement();
        this.unsubscribers = [];
        this._bindControls();
        this._syncAudioControls();
        this._setHeaderLiveVisible(false);
    }

    _ensureVideoElement() {
        let video = document.getElementById('streamVideo');
        if (!video && this.streamPlayerEl) {
            video = document.createElement('video');
            video.id = 'streamVideo';
            video.className = 'stream-video';
            video.autoplay = true;
            video.playsInline = true;
            video.muted = true;
            video.tabIndex = 0;
            this.streamPlayerEl.replaceChildren(video);
        }
        if (video) {
            const initialVol = this.volumeSlider ? (Number(this.volumeSlider.value) || 50) / 100 : 0.5;
            video.volume = Math.min(1, Math.max(0, initialVol));
            video.muted = true;
        }
        return video;
    }

    /**
     * Return the active `<video id="streamVideo">` element on the stage.
     * @returns {HTMLVideoElement|null}
     */
    getVideoElement() {
        return this.videoEl;
    }

    _bindControls() {
        const listen = (el, event, handler) => {
            if (!el) return;
            el.addEventListener(event, handler);
            this.unsubscribers.push(() => el.removeEventListener(event, handler));
        };

        listen(this.liveStatusCapsule, 'click', (e) => {
            e.stopPropagation();
            if (!this.statsPopover) return;
            const isHidden = this.statsPopover.classList.toggle('hidden');
            this.liveStatusCapsule.setAttribute('aria-expanded', String(!isHidden));
        });

        listen(document, 'click', (e) => {
            if (
                this.statsPopover &&
                !this.statsPopover.classList.contains('hidden') &&
                !this.statsPopover.contains(e.target) &&
                !this.liveStatusCapsule?.contains(e.target)
            ) {
                this.statsPopover.classList.add('hidden');
                this.liveStatusCapsule?.setAttribute('aria-expanded', 'false');
            }
        });

        listen(this.muteBtn, 'click', () => {
            if (!this.videoEl) return;
            if (this.mode === 'browser-host' || (this.mode === 'obs-host' && this.obsPreviewActive)) {
                this.videoEl.muted = true;
                this._syncAudioControls();
                return;
            }
            if (this.videoEl.muted) {
                this.videoEl.muted = false;
                if (this.videoEl.volume === 0) {
                    this.videoEl.volume = 0.5;
                }
                hideToast('#muteToast');
            } else {
                this.videoEl.muted = true;
            }
            this._syncAudioControls();
        });

        listen(this.volumeSlider, 'input', () => {
            if (!this.videoEl || !this.volumeSlider) return;
            const val = Math.min(100, Math.max(0, Number(this.volumeSlider.value) || 0));
            this.videoEl.volume = val / 100;
            if (this.mode !== 'browser-host' && !(this.mode === 'obs-host' && this.obsPreviewActive)) {
                if (val === 0) {
                    this.videoEl.muted = true;
                } else if (this.videoEl.muted) {
                    this.videoEl.muted = false;
                    hideToast('#muteToast');
                }
            }
            this._syncAudioControls();
        });

        listen(this.pipBtn, 'click', async () => {
            if (!this.videoEl) return;
            if (!document.pictureInPictureEnabled) {
                showErrorToast('当前浏览器不支持画中画模式');
                return;
            }
            try {
                if (document.pictureInPictureElement) {
                    await document.exitPictureInPicture();
                } else {
                    await this.videoEl.requestPictureInPicture();
                }
            } catch (err) {
                showErrorToast(`画中画操作失败: ${err?.message || err}`);
            }
        });

        listen(this.fullscreenBtn, 'click', async () => {
            const target = this.streamContainer || this.videoEl;
            if (!target) return;
            try {
                if (!document.fullscreenElement) {
                    await target.requestFullscreen();
                } else {
                    await document.exitFullscreen();
                }
            } catch (err) {
                showErrorToast(`全屏切换失败: ${err?.message || err}`);
            }
        });

        listen(document, 'fullscreenchange', () => {
            const icon = this.fullscreenBtn?.querySelector('i');
            if (!icon) return;
            const isFs = Boolean(document.fullscreenElement);
            icon.classList.toggle('fa-expand', !isFs);
            icon.classList.toggle('fa-compress', isFs);
        });

        listen(this.offlineStartLiveBtn, 'click', () => {
            this.onStartLiveClick?.();
        });

        listen(this.obsPreviewToggleBtn, 'click', async () => {
            if (this.obsActionBusy || !this.obsCallbacks.onTogglePreview) return;
            this.obsActionBusy = true;
            if (this.obsPreviewToggleBtn) this.obsPreviewToggleBtn.disabled = true;
            try {
                const wantPreview = !this.obsPreviewActive;
                await this.obsCallbacks.onTogglePreview(wantPreview);
            } finally {
                this.obsActionBusy = false;
                if (this.obsPreviewToggleBtn) this.obsPreviewToggleBtn.disabled = false;
            }
        });

        listen(this.obsForceStopBtn, 'click', async () => {
            if (this.obsActionBusy || !this.obsCallbacks.onForceStop) return;
            this.obsActionBusy = true;
            if (this.obsForceStopBtn) this.obsForceStopBtn.disabled = true;
            try {
                await this.obsCallbacks.onForceStop();
            } finally {
                this.obsActionBusy = false;
                if (this.obsForceStopBtn) this.obsForceStopBtn.disabled = false;
            }
        });
    }

    _syncAudioControls() {
        if (!this.videoEl) return;
        const muted = Boolean(this.videoEl.muted || this.videoEl.volume === 0);
        const icon = this.muteBtn?.querySelector('i');
        const tooltip = this.muteBtn?.querySelector('.tooltip');
        if (icon) {
            icon.classList.toggle('fa-volume-mute', muted);
            icon.classList.toggle('fa-volume-up', !muted);
        }
        if (tooltip) {
            tooltip.textContent = muted ? '取消静音' : '静音';
        }
        if (this.volumeSlider) {
            this.volumeSlider.value = muted ? '0' : String(Math.round((this.videoEl.volume ?? 0.5) * 100));
        }
    }

    _setHeaderLiveVisible(isLive) {
        if (!this.headerLiveBadge) return;
        this.headerLiveBadge.classList.remove('sm:flex');
        this.headerLiveBadge.classList.toggle('hidden', !isLive);
        this.headerLiveBadge.style.display = isLive ? 'flex' : 'none';
    }

    _updateCoverVisibility() {
        const shouldShowBackdrop =
            Boolean(this.coverUrl) &&
            (this.mode === 'offline' || (this.mode === 'obs-host' && !this.obsPreviewActive));

        if (this.offlineCoverImg) {
            if (this.coverUrl) {
                if (this.offlineCoverImg.getAttribute('src') !== this.coverUrl) {
                    this.offlineCoverImg.src = this.coverUrl;
                }
            } else {
                this.offlineCoverImg.removeAttribute('src');
            }
        }
        this.offlineCoverBackdrop?.classList.toggle('hidden', !shouldShowBackdrop);
    }

    _startDurationTimer(startedAt) {
        this._stopDurationTimer();
        const parsed = startedAt ? Date.parse(startedAt) : NaN;
        this.startedAtMs = Number.isFinite(parsed) ? parsed : Date.now();

        const tick = () => {
            if (!this.streamDurationEl || this.startedAtMs === null) return;
            const elapsedSecs = Math.max(0, Math.floor((Date.now() - this.startedAtMs) / 1000));
            this.streamDurationEl.textContent = formatTime(elapsedSecs);
        };
        tick();
        this.durationTimerId = window.setInterval(tick, 1000);
    }

    _stopDurationTimer() {
        if (this.durationTimerId !== null) {
            clearInterval(this.durationTimerId);
            this.durationTimerId = null;
        }
        this.startedAtMs = null;
        if (this.streamDurationEl) {
            this.streamDurationEl.textContent = '00:00:00';
        }
    }

    _applyObsCardLayout(previewing) {
        if (!this.obsStageCard) return;
        const inner = this.obsStageCard.firstElementChild;
        if (previewing) {
            this.obsStageCard.classList.remove(
                'inset-0',
                'z-[6]',
                'items-center',
                'justify-center',
                'p-4',
                'bg-black/65',
                'backdrop-blur-sm',
            );
            this.obsStageCard.classList.add(
                'bottom-14',
                'left-4',
                'right-4',
                'z-20',
                'flex',
                'justify-end',
                'pointer-events-none',
            );
            if (inner) {
                inner.classList.remove('max-w-md', 'p-5', 'space-y-4');
                inner.classList.add('max-w-sm', 'p-3', 'space-y-2', 'pointer-events-auto');
            }
            this.obsStageHint?.classList.add('hidden');
            if (this.obsPreviewToggleBtn) {
                const icon = this.obsPreviewToggleBtn.querySelector('i');
                const span = this.obsPreviewToggleBtn.querySelector('span');
                if (icon) icon.className = 'fas fa-eye-slash';
                if (span) span.textContent = '关闭静音预览';
            }
        } else {
            this.obsStageCard.classList.remove(
                'bottom-14',
                'left-4',
                'right-4',
                'z-20',
                'justify-end',
                'pointer-events-none',
            );
            this.obsStageCard.classList.add(
                'inset-0',
                'z-[6]',
                'flex',
                'items-center',
                'justify-center',
                'p-4',
                'bg-black/65',
                'backdrop-blur-sm',
            );
            if (inner) {
                inner.classList.remove('max-w-sm', 'p-3', 'space-y-2', 'pointer-events-auto');
                inner.classList.add('max-w-md', 'p-5', 'space-y-4');
            }
            this.obsStageHint?.classList.remove('hidden');
            if (this.obsPreviewToggleBtn) {
                const icon = this.obsPreviewToggleBtn.querySelector('i');
                const span = this.obsPreviewToggleBtn.querySelector('span');
                if (icon) icon.className = 'fas fa-eye';
                if (span) span.textContent = '拉流预览（静音）';
            }
        }
    }

    _clearStatsFields() {
        if (this.liveCapsuleBitrate) this.liveCapsuleBitrate.textContent = '--';
        if (this.statSource) this.statSource.textContent = '--';
        if (this.statPath) this.statPath.textContent = '--';
        if (this.statCodec) this.statCodec.textContent = '--';
        if (this.statResolution) this.statResolution.textContent = '--';
        if (this.statBitrate) this.statBitrate.textContent = '--';
        if (this.statRtt) this.statRtt.textContent = '--';
    }

    /**
     * Update the room cover URL and adjust stage backdrop visibility according to current mode.
     * @param {string|null} coverUrl
     */
    setCover(coverUrl) {
        this.coverUrl = coverUrl || null;
        this._updateCoverVisibility();
    }

    /**
     * Switch stage to offline state with optional cover backdrop and host-only Start Live CTA.
     * @param {{ isHost?: boolean, coverUrl?: string|null, title?: string }} [opts]
     */
    setOffline({ isHost = false, coverUrl, title } = {}) {
        this.mode = 'offline';
        this.obsPreviewActive = false;
        this.obsCallbacks = { onTogglePreview: null, onForceStop: null };
        if (coverUrl !== undefined) {
            this.coverUrl = coverUrl || null;
        }

        this._stopDurationTimer();
        this._setHeaderLiveVisible(false);
        hideToast('#muteToast');

        if (this.videoEl) {
            this.videoEl.srcObject = null;
            this.videoEl.classList.remove('mirror-video');
        }

        this.streamContainer?.classList.add('offline-stream');
        this.offlineOverlay?.classList.add('active');
        if (title !== undefined && this.offlineRoomTitle) {
            this.offlineRoomTitle.textContent = title || '';
        }
        this.offlineStartLiveBtn?.classList.toggle('hidden', !isHost);

        this.localPreviewTag?.classList.add('hidden');
        this._applyObsCardLayout(false);
        this.obsStageCard?.classList.add('hidden');
        this.hostLiveBar?.classList.add('hidden');
        this.liveStatusCapsule?.classList.add('hidden');
        this.statsPopover?.classList.add('hidden');
        this.liveStatusCapsule?.setAttribute('aria-expanded', 'false');
        this._clearStatsFields();
        this._updateCoverVisibility();
    }

    /**
     * Bind the host's local composite MediaStream directly to `<video muted>` (never pulls WHEP).
     * @param {MediaStream} stream
     * @param {string|number|Date} [startedAt]
     * @param {{ mirror?: boolean }} [opts]
     */
    setBrowserHostPreview(stream, startedAt, { mirror = false } = {}) {
        this.mode = 'browser-host';
        this.obsPreviewActive = false;
        this.obsCallbacks = { onTogglePreview: null, onForceStop: null };

        this._setHeaderLiveVisible(true);
        hideToast('#muteToast');

        this.streamContainer?.classList.remove('offline-stream');
        this.offlineOverlay?.classList.remove('active');
        this.offlineStartLiveBtn?.classList.add('hidden');
        this._applyObsCardLayout(false);
        this.obsStageCard?.classList.add('hidden');

        this.localPreviewTag?.classList.remove('hidden');
        this.hostLiveBar?.classList.remove('hidden');
        this.liveStatusCapsule?.classList.remove('hidden');
        this._updateCoverVisibility();

        if (this.videoEl) {
            if (this.videoEl.srcObject !== stream) {
                this.videoEl.srcObject = stream;
            }
            this.videoEl.muted = true;
            this.videoEl.classList.toggle('mirror-video', Boolean(mirror));
            this.videoEl.play().catch(() => {});
            this._syncAudioControls();
        }

        if (!this.durationTimerId) {
            this._startDurationTimer(startedAt);
        }
    }

    /**
     * Toggle local mirror display on browser-host preview `<video>`.
     * @param {boolean} mirrored
     */
    setLocalMirror(mirrored) {
        if (this.mode === 'browser-host' && this.videoEl) {
            this.videoEl.classList.toggle('mirror-video', Boolean(mirrored));
        }
    }

    /**
     * Enter the OBS host stage card without automatically pulling WHEP bandwidth.
     * @param {{ coverUrl?: string|null, startedAt?: string|number|Date, onTogglePreview?: (enable: boolean) => Promise<void>|void, onForceStop?: () => Promise<void>|void }} opts
     */
    setObsHostStage({ coverUrl, startedAt, onTogglePreview, onForceStop } = {}) {
        this.mode = 'obs-host';
        this.obsPreviewActive = false;
        this.obsCallbacks = {
            onTogglePreview: typeof onTogglePreview === 'function' ? onTogglePreview : null,
            onForceStop: typeof onForceStop === 'function' ? onForceStop : null,
        };
        if (coverUrl !== undefined) {
            this.coverUrl = coverUrl || null;
        }

        this._setHeaderLiveVisible(true);
        hideToast('#muteToast');

        this.streamContainer?.classList.remove('offline-stream');
        this.offlineOverlay?.classList.remove('active');
        this.offlineStartLiveBtn?.classList.add('hidden');
        this.localPreviewTag?.classList.add('hidden');
        this.hostLiveBar?.classList.add('hidden');

        if (this.videoEl) {
            this.videoEl.srcObject = null;
            this.videoEl.muted = true;
            this.videoEl.classList.remove('mirror-video');
            this._syncAudioControls();
        }

        this._applyObsCardLayout(false);
        this.obsStageCard?.classList.remove('hidden');
        this.liveStatusCapsule?.classList.remove('hidden');
        this._clearStatsFields();
        this._startDurationTimer(startedAt);
        this._updateCoverVisibility();
    }

    /**
     * Toggle OBS host muted WHEP preview on or off.
     * @param {boolean} active
     * @param {MediaStream|null} [stream]
     */
    setObsPreviewState(active, stream = null) {
        if (this.mode !== 'obs-host') return;
        this.obsPreviewActive = Boolean(active);
        this._applyObsCardLayout(this.obsPreviewActive);
        this._updateCoverVisibility();

        if (!this.videoEl) return;
        if (this.obsPreviewActive && stream) {
            if (this.videoEl.srcObject !== stream) {
                this.videoEl.srcObject = stream;
            }
            this.videoEl.muted = true;
            this.videoEl.play().catch(() => {});
        } else if (!this.obsPreviewActive) {
            this.videoEl.srcObject = null;
            this._clearStatsFields();
        }
        this._syncAudioControls();
    }

    /**
     * Attach a remote viewer MediaStream using Make-Before-Break seamless `video.srcObject` swap
     * while preserving mute and volume state across P2P <-> SFU cutovers.
     * @param {MediaStream} stream
     * @param {string|number|Date} [startedAt]
     * @param {{ preserveAudioState?: boolean }} [opts]
     */
    attachRemoteStream(stream, startedAt, { preserveAudioState = false } = {}) {
        const wasViewerPlaying = this.mode === 'viewer' && Boolean(this.videoEl?.srcObject);
        this.mode = 'viewer';
        this.obsPreviewActive = false;
        this.obsCallbacks = { onTogglePreview: null, onForceStop: null };

        this._setHeaderLiveVisible(true);
        this.streamContainer?.classList.remove('offline-stream');
        this.offlineOverlay?.classList.remove('active');
        this.offlineStartLiveBtn?.classList.add('hidden');
        this.localPreviewTag?.classList.add('hidden');
        this._applyObsCardLayout(false);
        this.obsStageCard?.classList.add('hidden');
        this.hostLiveBar?.classList.add('hidden');
        this.liveStatusCapsule?.classList.remove('hidden');
        this._updateCoverVisibility();

        if (this.videoEl && stream) {
            const prevMuted = wasViewerPlaying || preserveAudioState ? this.videoEl.muted : true;
            const prevVolume =
                wasViewerPlaying || preserveAudioState
                    ? this.videoEl.volume
                    : (this.volumeSlider ? (Number(this.volumeSlider.value) || 50) / 100 : 0.5);

            if (this.videoEl.srcObject !== stream) {
                this.videoEl.srcObject = stream;
            }
            this.videoEl.volume = Math.min(1, Math.max(0, prevVolume));
            this.videoEl.muted = prevMuted;
            this.videoEl.classList.remove('mirror-video');

            const playPromise = this.videoEl.play();
            if (playPromise && typeof playPromise.catch === 'function') {
                playPromise.catch(() => {
                    if (!this.videoEl) return;
                    this.videoEl.muted = true;
                    this._syncAudioControls();
                    this.videoEl.play().catch(() => {});
                    showToast('#muteToast', 5000);
                });
            }

            if (!wasViewerPlaying && !preserveAudioState && prevMuted) {
                showToast('#muteToast', 5000);
            }
            this._syncAudioControls();
        }

        if (!this.durationTimerId) {
            this._startDurationTimer(startedAt);
        } else if (startedAt) {
            const parsed = Date.parse(startedAt);
            if (Number.isFinite(parsed)) {
                this.startedAtMs = parsed;
            }
        }
    }

    /**
     * Update the top-left status capsule and diagnostic popover values.
     * @param {{ mode?: 'p2p'|'sfu'|string, viewerCount?: number, stats?: object|null, source?: 'browser'|'obs' }} [info]
     */
    updateStatsBadge({ mode, viewerCount, stats = null, source = 'browser' } = {}) {
        const isObs = source === 'obs';
        const isP2p = mode === 'p2p';

        if (this.liveCapsuleDot) {
            this.liveCapsuleDot.classList.remove('bg-emerald-400', 'bg-blue-400', 'bg-red-500');
            if (isObs) {
                this.liveCapsuleDot.classList.add('bg-red-500');
            } else if (isP2p) {
                this.liveCapsuleDot.classList.add('bg-emerald-400');
            } else {
                this.liveCapsuleDot.classList.add('bg-blue-400');
            }
        }

        if (this.liveCapsuleMode) {
            if (isObs) {
                this.liveCapsuleMode.textContent = 'SFU (OBS)';
            } else if (isP2p) {
                this.liveCapsuleMode.textContent = 'P2P';
            } else {
                this.liveCapsuleMode.textContent = 'SFU';
            }
        }

        const countNum = Number.isFinite(Number(viewerCount)) ? Number(viewerCount) : 0;
        if (this.liveCapsuleBitrate) {
            if (this.mode === 'obs-host' && !this.obsPreviewActive) {
                const elapsed = this.startedAtMs !== null
                    ? formatTime(Math.max(0, Math.floor((Date.now() - this.startedAtMs) / 1000)))
                    : '00:00:00';
                this.liveCapsuleBitrate.textContent = `${countNum} 观看 · ${elapsed}`;
            } else if (stats && typeof stats.bitrateKbps === 'number') {
                const peerSuffix =
                    this.mode === 'browser-host' && isP2p && typeof stats.peerCount === 'number'
                        ? ` (${stats.peerCount}人)`
                        : '';
                this.liveCapsuleBitrate.textContent = `${formatBitrateKbps(stats.bitrateKbps)}${peerSuffix}`;
            } else if (this.mode === 'browser-host' && isP2p) {
                const peers = typeof stats?.peerCount === 'number' ? stats.peerCount : 0;
                this.liveCapsuleBitrate.textContent = peers > 0 ? `${peers} 路直连` : '等待观众';
            } else {
                this.liveCapsuleBitrate.textContent = '--';
            }
        }

        if (this.statSource) {
            if (isObs) {
                this.statSource.textContent = 'OBS (WHIP)';
            } else if (this.mode === 'browser-host') {
                this.statSource.textContent = isP2p
                    ? `浏览器推流 · ${stats?.peerCount ?? 0} 路`
                    : '浏览器推流 (SFU)';
            } else {
                this.statSource.textContent = isP2p ? 'P2P 直连观看' : 'SFU 拉流观看';
            }
        }

        if (this.statPath) {
            this.statPath.textContent =
                stats?.candidatePairType ||
                (isObs ? 'SFU (OBS)' : isP2p ? 'P2P 直连' : 'SFU 中继');
        }

        if (this.statCodec) {
            this.statCodec.textContent = stats?.codec || '--';
        }

        if (this.statResolution) {
            if (stats?.width && stats?.height) {
                this.statResolution.textContent = stats.fps
                    ? `${stats.width}×${stats.height} @ ${stats.fps}fps`
                    : `${stats.width}×${stats.height}`;
            } else {
                this.statResolution.textContent = '--';
            }
        }

        if (this.statBitrate) {
            this.statBitrate.textContent =
                stats && typeof stats.bitrateKbps === 'number'
                    ? formatBitrateKbps(stats.bitrateKbps)
                    : '--';
        }

        if (this.statRtt) {
            const hasRtt = typeof stats?.rttMs === 'number';
            const hasLoss = typeof stats?.packetLossPct === 'number';
            if (hasRtt || hasLoss) {
                const rttText = hasRtt ? `${stats.rttMs} ms` : '--';
                const lossText = hasLoss ? `${stats.packetLossPct}%` : '--';
                this.statRtt.textContent = `${rttText} / ${lossText}`;
            } else {
                this.statRtt.textContent = '--';
            }
        }
    }

    /**
     * Clean up timers and event listeners when tearing down the page.
     */
    destroy() {
        this._stopDurationTimer();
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
