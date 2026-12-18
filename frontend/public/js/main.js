/**
 * Application entrypoint coordinating room hydration, chat UI, MediaCaptureManager,
 * WHIP/WHEP, P2P Host/Viewer managers, Make-Before-Break mode cutovers, StagePlayer,
 * BroadcastPanel, and clean unload disposal.
 */

import {
    fetchRoomDetail,
    fetchWsToken,
    getRoomIdFromUrl,
    startBrowserStream,
    stopStream,
    updateStreamPreference,
} from './api.js';
import { BroadcastPanel } from './broadcast-panel.js';
import { MediaCaptureManager } from './capture.js';
import {
    hideToast,
    initChatUI,
    showErrorToast,
    showSuccessToast,
    showWarningToast,
} from './chat.js';
import { P2pHostManager, P2pViewerManager } from './p2p-manager.js';
import { StagePlayer } from './player.js';
import { WhepPlayer, WhipPublisher } from './whip-whep.js';
import { RoomWsClient } from './ws-client.js';

function disableChatInput(placeholder) {
    const input = document.getElementById('messageInput');
    const sendBtn = document.getElementById('sendMessageBtn');
    if (input) {
        input.disabled = true;
        input.placeholder = placeholder;
    }
    if (sendBtn) {
        sendBtn.disabled = true;
    }
}

async function bootstrap() {
    if (document.activeElement && document.activeElement !== document.body) {
        document.activeElement.blur();
    }

    const loadingContainer = document.getElementById('loadingContainer');
    const streamContainer = document.querySelector('.stream-container');
    const offlineOverlay = document.getElementById('offlineOverlay');
    const broadcastBtn = document.getElementById('broadcastBtn');
    const stopLiveHeaderBtn = document.getElementById('stopLiveHeaderBtn');
    const offlineRoomTitle = document.getElementById('offlineRoomTitle');

    function hideLoadingOverlay() {
        if (loadingContainer) {
            loadingContainer.style.display = 'none';
        }
    }

    const roomId = getRoomIdFromUrl();
    if (!roomId) {
        hideLoadingOverlay();
        streamContainer?.classList.add('offline-stream');
        if (offlineOverlay) {
            offlineOverlay.textContent = '无效房间号';
            offlineOverlay.classList.add('active');
        }
        disableChatInput('无法连接到聊天。');
        showErrorToast('无法获取房间ID。');
        return;
    }

    const state = {
        isHost: false,
        isLive: false,
        hostId: null,
        roomDetail: null,
        iceServers: [],
        coverUrl: null,
        activeStream: null,
        liveMode: null,
        viewerCount: 0,
        isBrowserBroadcasting: false,
        startingBrowserStream: false,
        pendingPeerJoins: [],
        appliedTransportPref: null,
        appliedP2pLimit: null,
        obsPreviewActive: false,
        unloaded: false,
    };

    const capture = new MediaCaptureManager();
    const p2pHost = new P2pHostManager();
    const whip = new WhipPublisher();

    let activeViewerP2p = null;
    let pendingViewerP2p = null;
    let activeViewerWhep = null;
    let pendingViewerWhep = null;
    let playbackGen = 0;
    let statsTimerId = null;
    let whipGraceTimerId = null;
    let isHydratingRoom = false;
    let pendingStreamEvents = [];
    let hydrationGen = 0;
    let streamLifecycleQueue = Promise.resolve();

    function enqueueStreamLifecycle(task) {
        const run = streamLifecycleQueue.then(task, task);
        streamLifecycleQueue = run.catch((err) => {
            console.error('[main] stream lifecycle handler error:', err);
        });
        return run;
    }

    function clearWhipGraceTimer() {
        if (whipGraceTimerId !== null) {
            clearTimeout(whipGraceTimerId);
            whipGraceTimerId = null;
        }
    }

    function stopStatsPolling() {
        if (statsTimerId !== null) {
            clearInterval(statsTimerId);
            statsTimerId = null;
        }
    }

    function getNonHostViewerCount() {
        if (!state.activeStream) {
            return Math.max(0, state.viewerCount);
        }
        return Math.max(0, state.viewerCount - 1);
    }

    async function refreshStatsOnce() {
        if (!state.isLive || !state.activeStream) return;

        let stats = null;
        if (state.isBrowserBroadcasting) {
            if (state.liveMode === 'p2p') {
                stats = await p2pHost.getStats().catch(() => null);
            } else {
                stats = await whip.getStats().catch(() => null);
            }
        } else if (state.activeStream.source === 'obs' && state.isHost) {
            if (state.obsPreviewActive && activeViewerWhep) {
                stats = await activeViewerWhep.getStats().catch(() => null);
            }
        } else if (state.liveMode === 'p2p' && activeViewerP2p) {
            stats = await activeViewerP2p.getStats().catch(() => null);
        } else if (activeViewerWhep) {
            stats = await activeViewerWhep.getStats().catch(() => null);
        }

        stagePlayer.updateStatsBadge({
            mode: state.liveMode || state.activeStream.transport_mode,
            viewerCount: getNonHostViewerCount(),
            stats,
            source: state.activeStream.source,
        });
    }

    function startStatsPolling() {
        stopStatsPolling();
        refreshStatsOnce();
        statsTimerId = window.setInterval(() => {
            refreshStatsOnce();
        }, 1000);
    }

    async function stopViewerTransports() {
        playbackGen += 1;
        state.obsPreviewActive = false;

        if (pendingViewerP2p) {
            const pendingP2p = pendingViewerP2p;
            pendingViewerP2p = null;
            pendingP2p.close();
        }
        if (activeViewerP2p) {
            const p2p = activeViewerP2p;
            activeViewerP2p = null;
            p2p.close();
        }
        if (pendingViewerWhep) {
            const pending = pendingViewerWhep;
            pendingViewerWhep = null;
            await pending.stop().catch(() => {});
        }
        if (activeViewerWhep) {
            const whepInst = activeViewerWhep;
            activeViewerWhep = null;
            await whepInst.stop().catch(() => {});
        }
    }

    async function cleanupHostBroadcast({ keepalive = false } = {}) {
        clearWhipGraceTimer();
        state.isBrowserBroadcasting = false;
        state.startingBrowserStream = false;
        state.pendingPeerJoins = [];
        p2pHost.closeAll();
        await whip.stop({ keepalive }).catch(() => {});
        await capture.stopAll().catch(() => {});
    }

    function syncHostHeaderButtons() {
        const isHost = state.isHost;
        const isLive = state.isLive;
        broadcastBtn?.classList.toggle('hidden', !isHost);
        if (broadcastBtn) {
            const label = broadcastBtn.querySelector('span');
            if (label) {
                label.textContent = isLive ? '直播设置' : '开始直播';
            }
        }
        stopLiveHeaderBtn?.classList.toggle('hidden', !(isHost && isLive));
    }

    function resetStageToOffline(roomTitle) {
        stopStatsPolling();
        state.isLive = false;
        state.activeStream = null;
        state.liveMode = null;
        broadcastPanel.setLiveState(false, null);
        broadcastPanel.setObsLiveState(false, null);
        syncHostHeaderButtons();
        stagePlayer.setOffline({
            isHost: state.isHost,
            coverUrl: state.coverUrl,
            title: roomTitle ?? (state.roomDetail?.name || offlineRoomTitle?.textContent || ''),
        });
    }

    function showInitialOfflineStage() {
        if (state.roomDetail) return;
        stagePlayer.setOffline({
            isHost: state.isHost,
            coverUrl: state.coverUrl,
            title: offlineRoomTitle?.textContent || '',
        });
    }

    const ws = new RoomWsClient({
        tokenRefresher: () => fetchWsToken(),
    });

    const stagePlayer = new StagePlayer({
        onStartLiveClick: () => broadcastPanel.open('browser'),
    });

    const chat = initChatUI({
        roomId,
        currentUser: {
            name: document.getElementById('username')?.textContent?.trim() || '',
        },
        ws,
        onHostChanged: async (newHostId) => {
            state.hostId = newHostId;
            const myId = chat.getCurrentUserId();
            state.isHost = myId !== null && myId === newHostId;
            broadcastPanel.setHostStatus(state.isHost);
            syncHostHeaderButtons();

            if (!state.isHost && state.isBrowserBroadcasting) {
                await cleanupHostBroadcast();
            }
            if (!state.isLive) {
                stagePlayer.setOffline({
                    isHost: state.isHost,
                    coverUrl: state.coverUrl,
                    title: state.roomDetail?.name || offlineRoomTitle?.textContent || '',
                });
            }
        },
        onRoomNameChanged: (newName) => {
            if (state.roomDetail) {
                state.roomDetail.name = newName;
            }
            if (offlineRoomTitle) {
                offlineRoomTitle.textContent = newName;
            }
            broadcastPanel.setRoomName(newName);
        },
    });

    async function stopLiveBroadcast() {
        const sid = state.activeStream?.stream_id || null;
        if (state.isBrowserBroadcasting) {
            await cleanupHostBroadcast();
        }
        try {
            await stopStream(roomId, sid);
        } catch (err) {
            const msg = String(err?.message || '');
            if (err?.status === 404 || /not found/i.test(msg)) {
                await stopViewerTransports();
                resetStageToOffline();
            } else {
                showErrorToast(`停止直播失败: ${err?.message || err}`);
            }
        }
    }

    async function startBrowserBroadcast(settings) {
        state.startingBrowserStream = true;
        state.pendingPeerJoins = [];

        let stream;
        try {
            stream = await capture.buildBroadcastStream(settings);
        } catch (err) {
            state.startingBrowserStream = false;
            throw err;
        }

        let started;
        try {
            started = await startBrowserStream(roomId, {
                preference: settings.transport,
                p2pMaxViewers: settings.p2pLimit,
            });
        } catch (err) {
            state.startingBrowserStream = false;
            capture.isBroadcasting = false;
            throw err;
        }

        await stopViewerTransports();
        clearWhipGraceTimer();

        const startedAt =
            state.activeStream?.stream_id === started.stream_id && state.activeStream?.started_at
                ? state.activeStream.started_at
                : new Date().toISOString();
        const encodingOpts = {
            codec: settings.codec,
            maxBitrateBps: settings.maxBitrateBps,
            degradationPreference: settings.degradationPreference,
        };

        state.isLive = true;
        state.isBrowserBroadcasting = true;
        state.startingBrowserStream = false;
        state.liveMode = started.transport_mode;
        state.appliedTransportPref = settings.transport;
        state.appliedP2pLimit = settings.p2pLimit;
        state.activeStream = {
            stream_id: started.stream_id,
            publisher_id: chat.getCurrentUserId(),
            source: 'browser',
            transport_mode: started.transport_mode,
            started_at: startedAt,
        };

        try {
            if (started.transport_mode === 'sfu') {
                await whip.start({
                    whipUrl: started.whip_url || `/rtc/whip/${encodeURIComponent(roomId)}`,
                    stream,
                    iceServers: state.iceServers,
                    maxBitrateBps: encodingOpts.maxBitrateBps,
                    codec: encodingOpts.codec,
                    degradationPreference: encodingOpts.degradationPreference,
                });
            } else {
                p2pHost.init({
                    streamId: started.stream_id,
                    stream,
                    iceServers: state.iceServers,
                    ws,
                    encodingOpts,
                    onPeerCountChange: () => refreshStatsOnce(),
                });
                const queuedPeers = state.pendingPeerJoins.splice(0, state.pendingPeerJoins.length);
                for (const viewerId of queuedPeers) {
                    p2pHost.handlePeerJoin(viewerId);
                }
            }
        } catch (err) {
            await cleanupHostBroadcast();
            state.isLive = false;
            state.activeStream = null;
            state.liveMode = null;
            await stopStream(roomId, started.stream_id).catch(() => {});
            throw err;
        }

        broadcastPanel.setLiveState(true, 'browser');
        broadcastPanel.setObsLiveState(false, null);
        syncHostHeaderButtons();
        stagePlayer.setBrowserHostPreview(stream, startedAt, {
            mirror: settings.source === 'camera' && settings.mirrorPreview,
        });
        startStatsPolling();
        showSuccessToast(`直播已开启 (${started.transport_mode.toUpperCase()})`);
    }

    async function applyLiveSettings(settings) {
        if (!state.isBrowserBroadcasting || !state.activeStream) return;

        p2pHost.setEncodingOpts({
            codec: settings.codec,
            maxBitrateBps: settings.maxBitrateBps,
            degradationPreference: settings.degradationPreference,
        });
        if (whip) {
            whip.degradationPreference = settings.degradationPreference || 'balanced';
        }
        await applyLiveBitrate(settings.maxBitrateBps);
        capture.setAudioMix({
            systemEnabled: settings.systemEnabled,
            systemGain: settings.systemGain,
            micEnabled: settings.micEnabled,
            micGain: settings.micGain,
            micMuted: settings.micMuted,
            localMonitor: settings.localMonitor,
        });

        if (settings.micEnabled) {
            await capture.startMicPreview({
                deviceId: settings.micDeviceId,
                audioMode: settings.audioMode,
                gain: settings.micGain,
                localMonitor: settings.localMonitor,
            }).catch(() => {});
        } else {
            capture.stopMicPreview();
        }

        const transportChanged =
            state.appliedTransportPref !== settings.transport ||
            (settings.transport === 'auto' && state.appliedP2pLimit !== settings.p2pLimit);
        if (transportChanged) {
            await updateStreamPreference(roomId, state.activeStream.stream_id, {
                preference: settings.transport,
                p2pMaxViewers: settings.p2pLimit,
            });
            state.appliedTransportPref = settings.transport;
            state.appliedP2pLimit = settings.p2pLimit;
        }
    }

    async function switchLiveVideoSource(source, settings) {
        if (!state.isBrowserBroadcasting) return;
        const newTrack = await capture.switchVideoTrack(source, settings);
        await Promise.all([
            p2pHost.replaceVideoTrack(newTrack),
            whip.session ? whip.replaceVideoTrack(newTrack) : Promise.resolve(),
        ]);
        const composite = capture.getBroadcastStream();
        if (composite) {
            const refreshedStream = new MediaStream(composite.getTracks());
            stagePlayer.setBrowserHostPreview(refreshedStream, state.activeStream?.started_at, {
                mirror: source === 'camera' && settings.mirrorPreview,
            });
        }
    }

    async function applyLiveBitrate(bps) {
        if (!state.isBrowserBroadcasting) return;
        await Promise.all([
            p2pHost.setMaxBitrate(bps).catch(() => {}),
            whip.session ? whip.setMaxBitrate(bps).catch(() => {}) : Promise.resolve(),
        ]);
    }

    const broadcastPanel = new BroadcastPanel({
        roomId,
        capture,
        getStageVideoElement: () => stagePlayer.getVideoElement(),
        onStartBrowserLive: startBrowserBroadcast,
        onApplyLiveSettings: applyLiveSettings,
        onSwitchVideoSource: switchLiveVideoSource,
        onLiveBitrateChange: applyLiveBitrate,
        onMirrorChange: (mirrored) => {
            const isCam = broadcastPanel.getBroadcastSettings().source === 'camera';
            stagePlayer.setLocalMirror(isCam && mirrored);
        },
        onRoomNameUpdated: (newName) => {
            chat.setRoomName(newName);
            if (state.roomDetail) state.roomDetail.name = newName;
            if (offlineRoomTitle) offlineRoomTitle.textContent = newName;
        },
        onCoverUpdated: (coverUrl) => {
            state.coverUrl = coverUrl || null;
            stagePlayer.setCover(state.coverUrl);
        },
        onForceStopObs: stopLiveBroadcast,
    });

    capture.setOnTrackEnded(async ({ isBroadcasting }) => {
        if (isBroadcasting && state.isBrowserBroadcasting) {
            showWarningToast('屏幕共享已停止，正在结束直播...');
            await stopLiveBroadcast();
        } else {
            broadcastPanel.handlePreviewTrackEnded();
        }
    });

    stopLiveHeaderBtn?.addEventListener('click', () => {
        stopLiveBroadcast();
    });

    async function startViewerSfu(stream, { makeBeforeBreak = false } = {}) {
        const targetSid = stream.stream_id;
        const myGen = ++playbackGen;

        if (pendingViewerP2p) {
            const oldPendingP2p = pendingViewerP2p;
            pendingViewerP2p = null;
            oldPendingP2p.close();
        }
        if (!makeBeforeBreak && activeViewerP2p) {
            activeViewerP2p.close();
            activeViewerP2p = null;
        }
        if (pendingViewerWhep) {
            const oldPending = pendingViewerWhep;
            pendingViewerWhep = null;
            await oldPending.stop().catch(() => {});
        }
        if (!makeBeforeBreak && activeViewerWhep) {
            const old = activeViewerWhep;
            activeViewerWhep = null;
            await old.stop().catch(() => {});
        }
        if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
            return;
        }

        const nextWhep = new WhepPlayer();
        pendingViewerWhep = nextWhep;
        let pendingStream = null;
        let transportConnected = !makeBeforeBreak;
        let swapped = false;
        const whepUrl = `/rtc/whep/${encodeURIComponent(roomId)}?stream_id=${encodeURIComponent(targetSid)}`;

        const commitSwap = () => {
            if (swapped || !pendingStream || !transportConnected) return;
            if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) return;
            swapped = true;
            if (pendingViewerWhep === nextWhep) {
                pendingViewerWhep = null;
            }
            stagePlayer.attachRemoteStream(pendingStream, stream.started_at, {
                preserveAudioState: makeBeforeBreak,
            });
            const prevWhep = activeViewerWhep;
            activeViewerWhep = nextWhep;
            if (prevWhep && prevWhep !== nextWhep) {
                prevWhep.stop().catch(() => {});
            }
            if (activeViewerP2p) {
                activeViewerP2p.close();
                activeViewerP2p = null;
            }
            refreshStatsOnce();
        };

        try {
            await nextWhep.start({
                whepUrl,
                iceServers: state.iceServers,
                onTrack: (remoteStream) => {
                    if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                        return;
                    }
                    pendingStream = remoteStream;
                    commitSwap();
                },
                onConnectionStateChange: (connState) => {
                    if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                        return;
                    }
                    if (connState === 'connected') {
                        transportConnected = true;
                        commitSwap();
                    } else if (connState === 'failed' && !swapped) {
                        if (pendingViewerWhep === nextWhep) {
                            pendingViewerWhep = null;
                        }
                        nextWhep.stop().catch(() => {});
                    }
                },
                onIceConnectionStateChange: (iceState, pc) => {
                    if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                        return;
                    }
                    if ((iceState === 'connected' || iceState === 'completed') && (!pc || !('connectionState' in pc))) {
                        transportConnected = true;
                        commitSwap();
                    }
                },
            });

            if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                if (pendingViewerWhep === nextWhep) {
                    pendingViewerWhep = null;
                }
                await nextWhep.stop().catch(() => {});
            } else {
                if (nextWhep.session?.pc?.connectionState === 'connected') {
                    transportConnected = true;
                    commitSwap();
                }
                if (swapped && pendingViewerWhep === nextWhep) {
                    pendingViewerWhep = null;
                }
            }
        } catch (err) {
            if (pendingViewerWhep === nextWhep) {
                pendingViewerWhep = null;
            }
            await nextWhep.stop().catch(() => {});
            if (myGen === playbackGen && state.activeStream?.stream_id === targetSid) {
                showErrorToast(`SFU 拉流失败: ${err?.message || err}`);
            }
        }
    }

    async function startViewerP2p(stream, { makeBeforeBreak = false } = {}) {
        const targetSid = stream.stream_id;
        const myGen = ++playbackGen;

        if (pendingViewerWhep) {
            const oldPending = pendingViewerWhep;
            pendingViewerWhep = null;
            await oldPending.stop().catch(() => {});
        }
        if (pendingViewerP2p) {
            const oldPendingP2p = pendingViewerP2p;
            pendingViewerP2p = null;
            oldPendingP2p.close();
        }
        if (!makeBeforeBreak && activeViewerWhep) {
            const old = activeViewerWhep;
            activeViewerWhep = null;
            await old.stop().catch(() => {});
        }
        if (!makeBeforeBreak && activeViewerP2p) {
            activeViewerP2p.close();
            activeViewerP2p = null;
        }
        if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
            return;
        }

        const nextP2p = new P2pViewerManager();
        if (makeBeforeBreak) {
            pendingViewerP2p = nextP2p;
        } else {
            activeViewerP2p = nextP2p;
        }
        let pendingStream = null;
        let transportConnected = !makeBeforeBreak;
        let swapped = false;

        const commitSwap = () => {
            if (swapped || !pendingStream || !transportConnected) return;
            if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) return;
            swapped = true;
            if (pendingViewerP2p === nextP2p) {
                pendingViewerP2p = null;
            }
            if (activeViewerP2p && activeViewerP2p !== nextP2p) {
                activeViewerP2p.close();
            }
            activeViewerP2p = nextP2p;
            stagePlayer.attachRemoteStream(pendingStream, stream.started_at, {
                preserveAudioState: makeBeforeBreak,
            });
            if (activeViewerWhep) {
                const oldWhep = activeViewerWhep;
                activeViewerWhep = null;
                oldWhep.stop().catch(() => {});
            }
            refreshStatsOnce();
        };

        nextP2p.start({
            streamId: targetSid,
            iceServers: state.iceServers,
            ws,
            onTrack: (remoteStream) => {
                if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                    return;
                }
                pendingStream = remoteStream;
                commitSwap();
            },
            onConnected: () => {
                if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                    return;
                }
                transportConnected = true;
                commitSwap();
                refreshStatsOnce();
            },
            onFailed: (reason) => {
                console.warn(`[main] P2P viewer connection failed (${reason}); awaiting SFU fallback`);
                if (!swapped && pendingViewerP2p === nextP2p) {
                    pendingViewerP2p = null;
                    nextP2p.close();
                }
            },
        });
    }

    async function toggleObsMutedPreview(enable) {
        if (!state.isLive || !state.activeStream || state.activeStream.source !== 'obs' || !state.isHost) {
            return;
        }
        const targetSid = state.activeStream.stream_id;
        if (!enable) {
            playbackGen += 1;
            state.obsPreviewActive = false;
            if (activeViewerWhep) {
                const old = activeViewerWhep;
                activeViewerWhep = null;
                await old.stop().catch(() => {});
            }
            stagePlayer.setObsPreviewState(false, null);
            refreshStatsOnce();
            return;
        }

        const myGen = ++playbackGen;
        if (activeViewerWhep) {
            const old = activeViewerWhep;
            activeViewerWhep = null;
            await old.stop().catch(() => {});
        }
        const previewWhep = new WhepPlayer();
        activeViewerWhep = previewWhep;
        const whepUrl = `/rtc/whep/${encodeURIComponent(roomId)}?stream_id=${encodeURIComponent(targetSid)}`;

        try {
            let shown = false;
            await previewWhep.start({
                whepUrl,
                iceServers: state.iceServers,
                onTrack: (remoteStream) => {
                    if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) return;
                    if (!shown) {
                        shown = true;
                        state.obsPreviewActive = true;
                        stagePlayer.setObsPreviewState(true, remoteStream);
                        refreshStatsOnce();
                    }
                },
            });
            if (myGen !== playbackGen || state.activeStream?.stream_id !== targetSid) {
                await previewWhep.stop().catch(() => {});
            }
        } catch (err) {
            if (activeViewerWhep === previewWhep) {
                activeViewerWhep = null;
            }
            await previewWhep.stop().catch(() => {});
            if (myGen === playbackGen) {
                state.obsPreviewActive = false;
                stagePlayer.setObsPreviewState(false, null);
                showErrorToast(`开启 OBS 预览失败: ${err?.message || err}`);
            }
        }
    }

    async function activateStageForStream(stream) {
        if (!stream) return;
        state.isLive = true;
        state.activeStream = stream;
        state.liveMode = stream.transport_mode;

        broadcastPanel.setObsLiveState(stream.source === 'obs', stream.stream_id);
        broadcastPanel.setLiveState(true, stream.source);
        syncHostHeaderButtons();

        if (stream.source === 'obs' && state.isHost) {
            await stopViewerTransports();
            if (!state.isLive || state.activeStream?.stream_id !== stream.stream_id) {
                return;
            }
            stagePlayer.setObsHostStage({
                coverUrl: state.coverUrl,
                startedAt: stream.started_at,
                onTogglePreview: toggleObsMutedPreview,
                onForceStop: stopLiveBroadcast,
            });
            startStatsPolling();
            return;
        }

        if (stream.transport_mode === 'sfu') {
            await startViewerSfu(stream, { makeBeforeBreak: false });
        } else {
            await startViewerP2p(stream, { makeBeforeBreak: false });
        }
        if (!state.isLive || state.activeStream?.stream_id !== stream.stream_id) {
            return;
        }
        startStatsPolling();
    }

    function isSelfStream(data) {
        if (!data) return false;
        const myId = chat.getCurrentUserId();
        return (
            data.stream_id === state.activeStream?.stream_id ||
            (myId !== null
                ? data.publisher_id === myId
                : state.isHost && state.hostId !== null && data.publisher_id === state.hostId)
        );
    }

    function reconcileHydratedStream(initialStream, events) {
        let stream = initialStream ? { ...initialStream } : null;
        for (const evt of events) {
            const d = evt?.data;
            if (!d) continue;
            if (evt.type === 'stream_started') {
                if (!d.stream_id) continue;
                if (!stream || stream.stream_id !== d.stream_id) {
                    stream = { ...d };
                }
            } else if (evt.type === 'stream_mode_changed') {
                if (!d.stream_id) continue;
                if (stream && stream.stream_id === d.stream_id) {
                    stream.transport_mode = d.transport_mode;
                }
            } else if (evt.type === 'stream_ended') {
                if (stream && (!d.stream_id || d.stream_id === stream.stream_id)) {
                    stream = null;
                }
            }
        }
        return stream;
    }

    function applyBrowserHostModeChange(streamId, nextMode) {
        if (nextMode === 'sfu') {
            clearWhipGraceTimer();
            p2pHost.closeAllWithGrace(3000);
        } else if (nextMode === 'p2p') {
            const stream = capture.getBroadcastStream();
            if (stream) {
                p2pHost.init({
                    streamId,
                    stream,
                    iceServers: state.iceServers,
                    ws,
                    encodingOpts: broadcastPanel.getEncodingOpts(),
                    onPeerCountChange: () => refreshStatsOnce(),
                });
            }
            clearWhipGraceTimer();
            whipGraceTimerId = window.setTimeout(() => {
                whipGraceTimerId = null;
                if (state.isBrowserBroadcasting && state.liveMode === 'p2p') {
                    whip.stop().catch(() => {});
                }
            }, 3000);
        }
        refreshStatsOnce();
    }

    async function hydrateRoomState() {
        const myHydrationGen = ++hydrationGen;
        isHydratingRoom = true;
        pendingStreamEvents = [];
        try {
            await streamLifecycleQueue;
            if (myHydrationGen !== hydrationGen || state.unloaded) return;
            const detail = await fetchRoomDetail(roomId);
            if (myHydrationGen !== hydrationGen || state.unloaded) return;

            state.roomDetail = detail;
            state.hostId = detail?.host_id ?? null;
            state.iceServers = Array.isArray(detail?.ice_servers) ? detail.ice_servers : [];
            state.coverUrl = detail?.cover_url || null;
            state.viewerCount = Number(detail?.member_cnt) || 0;

            if (detail?.host_id !== undefined) {
                chat.setHostId(detail.host_id);
            }
            if (detail?.name) {
                chat.setRoomName(detail.name);
                if (offlineRoomTitle) offlineRoomTitle.textContent = detail.name;
                broadcastPanel.setRoomName(detail.name);
            }
            if (detail?.member_cnt !== undefined) {
                chat.updateViewerCount(detail.member_cnt);
            }

            await chat.refreshViewers();
            if (myHydrationGen !== hydrationGen || state.unloaded) return;

            const myId = chat.getCurrentUserId();
            state.isHost = myId !== null && state.hostId !== null ? myId === state.hostId : Boolean(detail?.hosting);

            broadcastPanel.setHostStatus(state.isHost);
            broadcastPanel.setCover(state.coverUrl);
            stagePlayer.setCover(state.coverUrl);

            const detailStream =
                Array.isArray(detail?.streams) && detail.streams.length > 0 ? detail.streams[0] : null;
            const bufferedEvents = pendingStreamEvents.splice(0, pendingStreamEvents.length);
            const activeStream = reconcileHydratedStream(detailStream, bufferedEvents);

            if (state.isBrowserBroadcasting) {
                if (
                    !activeStream ||
                    activeStream.source !== 'browser' ||
                    activeStream.stream_id !== state.activeStream?.stream_id
                ) {
                    await cleanupHostBroadcast();
                    if (myHydrationGen !== hydrationGen || state.unloaded) return;
                    showWarningToast('WebSocket 重连期间原直播已结束');
                    if (!activeStream) {
                        await stopViewerTransports();
                        if (myHydrationGen !== hydrationGen || state.unloaded) return;
                        resetStageToOffline(detail?.name || '');
                    } else {
                        await activateStageForStream(activeStream);
                    }
                } else {
                    const prevMode = state.liveMode;
                    state.activeStream = activeStream;
                    state.liveMode = activeStream.transport_mode;
                    broadcastPanel.setLiveState(true, 'browser');
                    syncHostHeaderButtons();
                    if (prevMode !== activeStream.transport_mode) {
                        applyBrowserHostModeChange(activeStream.stream_id, activeStream.transport_mode);
                    }
                    startStatsPolling();
                }
            } else if (
                state.startingBrowserStream &&
                activeStream?.source === 'browser' &&
                isSelfStream(activeStream)
            ) {
                state.isLive = true;
                state.activeStream = activeStream;
                state.liveMode = activeStream.transport_mode;
                broadcastPanel.setLiveState(true, 'browser');
                broadcastPanel.setObsLiveState(false, null);
                syncHostHeaderButtons();
            } else if (!activeStream) {
                await stopViewerTransports();
                if (myHydrationGen !== hydrationGen || state.unloaded) return;
                resetStageToOffline(detail?.name || '');
            } else if (
                state.isLive &&
                state.activeStream &&
                activeStream.stream_id === state.activeStream.stream_id &&
                activeStream.started_at === state.activeStream.started_at &&
                activeStream.transport_mode === 'sfu' &&
                state.liveMode === 'sfu' &&
                ((activeStream.source === 'obs' && state.isHost) ||
                    Boolean(activeViewerWhep?.session && !activeViewerWhep.session.stopped))
            ) {
                state.activeStream = activeStream;
                state.liveMode = activeStream.transport_mode;
                broadcastPanel.setObsLiveState(activeStream.source === 'obs', activeStream.stream_id);
                broadcastPanel.setLiveState(true, activeStream.source);
                syncHostHeaderButtons();
                startStatsPolling();
            } else {
                await activateStageForStream(activeStream);
            }

            while (pendingStreamEvents.length > 0 && myHydrationGen === hydrationGen && !state.unloaded) {
                const nextEvents = pendingStreamEvents.splice(0, pendingStreamEvents.length);
                for (const evt of nextEvents) {
                    if (myHydrationGen !== hydrationGen || state.unloaded) break;
                    if (evt.type === 'stream_started') {
                        await handleStreamStarted(evt.data);
                    } else if (evt.type === 'stream_mode_changed') {
                        await handleStreamModeChanged(evt.data);
                    } else if (evt.type === 'stream_ended') {
                        await handleStreamEnded(evt.data);
                    }
                }
            }
        } catch (err) {
            console.error('获取房间详情失败:', err);
            showErrorToast('无法获取房间详情。');
        } finally {
            if (myHydrationGen === hydrationGen) {
                isHydratingRoom = false;
                pendingStreamEvents = [];
                hideLoadingOverlay();
            }
        }
    }

    ws.on('open', async () => {
        hideToast('#warningToast');
        showSuccessToast('实时聊天连接成功。');
        await hydrateRoomState();
    });

    ws.on('reconnecting', ({ delayMs }) => {
        const secs = Math.max(1, Math.round(delayMs / 1000));
        showWarningToast(`WebSocket 连接已断开，${secs}s 后尝试重连...`, -1);
    });

    ws.on('close', (info) => {
        hideLoadingOverlay();
        showInitialOfflineStage();
        if (info.code === 4004) {
            showErrorToast('房间不存在或无法加入。');
            disableChatInput('无法连接到聊天。');
        } else if (info.isFatalClientError) {
            showErrorToast(`连接错误：${info.reason || `未知错误(代码: ${info.code})`}`);
            disableChatInput('无法连接到聊天。');
        } else if (info.isPongTimeout) {
            showWarningToast('与服务器的连接可能已断开，正在尝试重新连接...', -1);
        }
    });

    ws.on('error', () => {
        hideLoadingOverlay();
        showInitialOfflineStage();
        showErrorToast('WebSocket连接发生错误。');
    });

    ws.on('join', (data) => {
        if (data?.capacity !== undefined) {
            state.viewerCount = Number(data.capacity) || 0;
            refreshStatsOnce();
        }
    });

    ws.on('leave', (data) => {
        if (data?.capacity !== undefined) {
            state.viewerCount = Number(data.capacity) || 0;
            refreshStatsOnce();
        }
    });

    ws.on('room_cover_updated', (data) => {
        state.coverUrl = data?.cover_url || null;
        stagePlayer.setCover(state.coverUrl);
        broadcastPanel.setCover(state.coverUrl);
    });

    ws.on('stream_started', (data) => {
        if (!data?.stream_id) return;
        if (isHydratingRoom) {
            pendingStreamEvents.push({ type: 'stream_started', data });
            return;
        }
        enqueueStreamLifecycle(async () => {
            if (isHydratingRoom) {
                pendingStreamEvents.push({ type: 'stream_started', data });
                return;
            }
            await handleStreamStarted(data);
        });
    });

    async function handleStreamStarted(data) {
        if (!data?.stream_id) return;
        const matchesSelf = isSelfStream(data);

        if (
            (state.isBrowserBroadcasting || state.startingBrowserStream) &&
            data.source === 'browser' &&
            matchesSelf
        ) {
            state.isLive = true;
            state.activeStream = data;
            state.liveMode = data.transport_mode;
            broadcastPanel.setLiveState(true, 'browser');
            broadcastPanel.setObsLiveState(false, null);
            syncHostHeaderButtons();
            return;
        }

        if (state.isBrowserBroadcasting) {
            await cleanupHostBroadcast();
        }

        const sameStartedAt =
            !data.started_at ||
            !state.activeStream?.started_at ||
            state.activeStream.started_at === data.started_at;
        if (
            state.isLive &&
            state.activeStream?.stream_id === data.stream_id &&
            state.liveMode === data.transport_mode &&
            sameStartedAt
        ) {
            return;
        }

        await activateStageForStream(data);
    }

    ws.on('rtc_prepare_sfu', async (data) => {
        if (!state.isBrowserBroadcasting || !state.activeStream || data?.stream_id !== state.activeStream.stream_id) {
            return;
        }
        clearWhipGraceTimer();
        const stream = capture.getBroadcastStream();
        if (!stream) return;

        const encodingOpts = broadcastPanel.getEncodingOpts();
        try {
            await whip.start({
                whipUrl: data.whip_url || `/rtc/whip/${encodeURIComponent(roomId)}`,
                stream,
                iceServers: state.iceServers,
                maxBitrateBps: encodingOpts.maxBitrateBps,
                codec: encodingOpts.codec,
                degradationPreference: encodingOpts.degradationPreference,
            });
            if (!state.isBrowserBroadcasting || state.activeStream?.stream_id !== data.stream_id) {
                await whip.stop().catch(() => {});
            }
        } catch (err) {
            console.error('[main] rtc_prepare_sfu WHIP start failed:', err);
            showWarningToast(`切换 SFU 通道失败: ${err?.message || err}`);
        }
    });

    async function handleStreamModeChanged(data) {
        if (!state.activeStream || data?.stream_id !== state.activeStream.stream_id) {
            return;
        }
        const nextMode = data.transport_mode;
        if (state.liveMode === nextMode) {
            return;
        }
        state.liveMode = nextMode;
        state.activeStream.transport_mode = nextMode;

        if (state.isBrowserBroadcasting) {
            applyBrowserHostModeChange(data.stream_id, nextMode);
            return;
        }

        if (state.activeStream.source === 'obs' && state.isHost) {
            refreshStatsOnce();
            return;
        }

        // Viewer Make-Before-Break cutover
        if (nextMode === 'sfu') {
            await startViewerSfu(state.activeStream, { makeBeforeBreak: true });
        } else if (nextMode === 'p2p') {
            await startViewerP2p(state.activeStream, { makeBeforeBreak: true });
        }
        refreshStatsOnce();
    }

    ws.on('stream_mode_changed', (data) => {
        if (!data?.stream_id) return;
        if (isHydratingRoom) {
            pendingStreamEvents.push({ type: 'stream_mode_changed', data });
            return;
        }
        enqueueStreamLifecycle(async () => {
            if (isHydratingRoom) {
                pendingStreamEvents.push({ type: 'stream_mode_changed', data });
                return;
            }
            await handleStreamModeChanged(data);
        });
    });

    async function handleStreamEnded(data) {
        if (state.activeStream && data?.stream_id && data.stream_id !== state.activeStream.stream_id) {
            return;
        }
        if (state.isBrowserBroadcasting) {
            await cleanupHostBroadcast();
        }
        await stopViewerTransports();
        resetStageToOffline();
    }

    ws.on('stream_ended', (data) => {
        if (isHydratingRoom) {
            pendingStreamEvents.push({ type: 'stream_ended', data });
            return;
        }
        enqueueStreamLifecycle(async () => {
            if (isHydratingRoom) {
                pendingStreamEvents.push({ type: 'stream_ended', data });
                return;
            }
            await handleStreamEnded(data);
        });
    });

    ws.on('rtc_peer_join', (data) => {
        if (!data || data.viewer_id === undefined) return;
        if (state.startingBrowserStream) {
            if (!state.pendingPeerJoins.includes(data.viewer_id)) {
                state.pendingPeerJoins.push(data.viewer_id);
            }
            return;
        }
        if (state.isBrowserBroadcasting && data.stream_id === state.activeStream?.stream_id) {
            p2pHost.handlePeerJoin(data.viewer_id);
        }
    });

    ws.on('rtc_peer_leave', (data) => {
        if (!data || data.viewer_id === undefined) return;
        state.pendingPeerJoins = state.pendingPeerJoins.filter((id) => id !== data.viewer_id);
        if (state.isBrowserBroadcasting && data.stream_id === state.activeStream?.stream_id) {
            p2pHost.handlePeerLeave(data.viewer_id);
        }
    });

    ws.on('rtc_offer', (data) => {
        if (!data || !state.activeStream || data.stream_id !== state.activeStream.stream_id) return;
        const viewerP2p = pendingViewerP2p || activeViewerP2p;
        if (!state.isBrowserBroadcasting && viewerP2p) {
            viewerP2p.handleOffer(data.from_user_id, data.sdp);
        }
    });

    ws.on('rtc_answer', (data) => {
        if (!data || !state.activeStream || data.stream_id !== state.activeStream.stream_id) return;
        if (state.isBrowserBroadcasting) {
            p2pHost.handleAnswer(data.from_user_id, data.sdp);
        }
    });

    ws.on('rtc_ice', (data) => {
        if (!data || !state.activeStream || data.stream_id !== state.activeStream.stream_id) return;
        const viewerP2p = pendingViewerP2p || activeViewerP2p;
        if (state.isBrowserBroadcasting) {
            p2pHost.handleIce(data.from_user_id, data.candidate);
        } else if (viewerP2p) {
            viewerP2p.handleIce(data.from_user_id, data.candidate);
        }
    });

    ws.on('rtc_force_stop', async (data) => {
        if (!state.isBrowserBroadcasting) return;
        if (data?.stream_id && state.activeStream?.stream_id && data.stream_id !== state.activeStream.stream_id) {
            return;
        }
        stopStatsPolling();
        await cleanupHostBroadcast();
        state.isLive = false;
        state.activeStream = null;
        state.liveMode = null;
        broadcastPanel.setLiveState(false, null);
        syncHostHeaderButtons();
        stagePlayer.setOffline({
            isHost: state.isHost,
            coverUrl: state.coverUrl,
            title: state.roomDetail?.name || offlineRoomTitle?.textContent || '',
        });
        showWarningToast('当前推流已停止（房主变更或被新推流替换）。');
    });

    const handlePageTeardown = () => {
        if (state.unloaded) return;
        state.unloaded = true;
        stopStatsPolling();
        clearWhipGraceTimer();
        p2pHost.closeAll();
        pendingViewerP2p?.close();
        pendingViewerP2p = null;
        activeViewerP2p?.close();
        activeViewerP2p = null;
        whip.stop({ keepalive: true }).catch(() => {});
        pendingViewerWhep?.stop({ keepalive: true }).catch(() => {});
        pendingViewerWhep = null;
        activeViewerWhep?.stop({ keepalive: true }).catch(() => {});
        activeViewerWhep = null;
        capture.stopAll().catch(() => {});
        stagePlayer.destroy();
        broadcastPanel.destroy();
        chat.destroy();
        ws.close();
    };

    window.addEventListener('pagehide', handlePageTeardown);
    window.addEventListener('beforeunload', handlePageTeardown);

    try {
        const token = await fetchWsToken();
        ws.connect(roomId, token);
    } catch (err) {
        console.error('获取 WebSocket 令牌失败:', err);
        hideLoadingOverlay();
        showInitialOfflineStage();
        disableChatInput('聊天凭证获取失败。');
        showErrorToast(err.message || '无法获取WebSocket令牌。');
    }
}

document.addEventListener('DOMContentLoaded', bootstrap);
