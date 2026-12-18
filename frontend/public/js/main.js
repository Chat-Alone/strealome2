import {
    fetchRoomDetail,
    fetchWsToken,
    getRoomIdFromUrl,
} from './api.js';
import {
    initChatUI,
    showErrorToast,
    showSuccessToast,
    showWarningToast,
    hideToast,
} from './chat.js';
import { RoomWsClient } from './ws-client.js';

/**
 * Initial application entrypoint (Task 7 foundation).
 * Tasks 8–9 integrate capture, WHIP/WHEP, P2P manager, stage player, and broadcast panel here.
 */
function setupBasicStageAndModalFoundation({ onOpenModal, onSwitchTab }) {
    const broadcastBtn = document.getElementById('broadcastBtn');
    const offlineStartLiveBtn = document.getElementById('offlineStartLiveBtn');
    const broadcastModal = document.getElementById('broadcastModal');
    const broadcastModalPanel = document.getElementById('broadcastModalPanel');
    const closeBroadcastModalBtn = document.getElementById('closeBroadcastModal');
    const cancelBroadcastModalBtn = document.getElementById('cancelBroadcastModalBtn');
    const tabBrowserLive = document.getElementById('tabBrowserLive');
    const tabObsWhip = document.getElementById('tabObsWhip');
    const browserLivePanel = document.getElementById('browserLivePanel');
    const obsWhipPanel = document.getElementById('obsWhipPanel');
    const liveStatusCapsule = document.getElementById('liveStatusCapsule');
    const statsPopover = document.getElementById('statsPopover');

    function openModal() {
        if (!broadcastModal) return;
        broadcastModal.classList.remove('hidden');
        broadcastModalPanel?.classList.remove('modal-animate-out');
        broadcastModalPanel?.classList.add('modal-animate-in');
        document.body.classList.add('overflow-hidden');
        onOpenModal?.();
    }

    function closeModal() {
        if (!broadcastModal || broadcastModal.classList.contains('hidden')) return;
        broadcastModal.classList.add('hidden');
        broadcastModalPanel?.classList.remove('modal-animate-in');
        document.body.classList.remove('overflow-hidden');
    }

    function setActiveTab(tab) {
        const isBrowser = tab !== 'obs';
        tabBrowserLive?.classList.toggle('tab-active', isBrowser);
        tabBrowserLive?.classList.toggle('text-[var(--text-secondary)]', !isBrowser);
        tabBrowserLive?.setAttribute('aria-selected', String(isBrowser));

        tabObsWhip?.classList.toggle('tab-active', !isBrowser);
        tabObsWhip?.classList.toggle('text-[var(--text-secondary)]', isBrowser);
        tabObsWhip?.setAttribute('aria-selected', String(!isBrowser));

        browserLivePanel?.classList.toggle('hidden', !isBrowser);
        obsWhipPanel?.classList.toggle('hidden', isBrowser);
        onSwitchTab?.(tab);
    }

    broadcastBtn?.addEventListener('click', openModal);
    offlineStartLiveBtn?.addEventListener('click', openModal);
    closeBroadcastModalBtn?.addEventListener('click', closeModal);
    cancelBroadcastModalBtn?.addEventListener('click', closeModal);
    broadcastModal?.addEventListener('click', (e) => {
        if (e.target === broadcastModal) closeModal();
    });
    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && broadcastModal && !broadcastModal.classList.contains('hidden')) {
            closeModal();
        }
    });

    tabBrowserLive?.addEventListener('click', () => setActiveTab('browser'));
    tabObsWhip?.addEventListener('click', () => setActiveTab('obs'));

    liveStatusCapsule?.addEventListener('click', (e) => {
        e.stopPropagation();
        if (!statsPopover) return;
        const hidden = statsPopover.classList.toggle('hidden');
        liveStatusCapsule.setAttribute('aria-expanded', String(!hidden));
    });
    document.addEventListener('click', (e) => {
        if (
            statsPopover &&
            !statsPopover.classList.contains('hidden') &&
            !statsPopover.contains(e.target) &&
            !liveStatusCapsule?.contains(e.target)
        ) {
            statsPopover.classList.add('hidden');
            liveStatusCapsule?.setAttribute('aria-expanded', 'false');
        }
    });
}

function applyCoverBackdrop(coverUrl) {
    const backdrop = document.getElementById('offlineCoverBackdrop');
    const img = document.getElementById('offlineCoverImg');
    const modalPreviewImg = document.getElementById('coverPreviewImg');
    const modalPlaceholder = document.getElementById('coverPreviewPlaceholder');

    if (coverUrl) {
        if (img) img.src = coverUrl;
        backdrop?.classList.remove('hidden');
        if (modalPreviewImg) {
            modalPreviewImg.src = coverUrl;
            modalPreviewImg.classList.remove('hidden');
        }
        modalPlaceholder?.classList.add('hidden');
    } else {
        if (img) img.removeAttribute('src');
        backdrop?.classList.add('hidden');
        if (modalPreviewImg) {
            modalPreviewImg.removeAttribute('src');
            modalPreviewImg.classList.add('hidden');
        }
        modalPlaceholder?.classList.remove('hidden');
    }
}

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
    const offlineStartLiveBtn = document.getElementById('offlineStartLiveBtn');
    const broadcastTitleInput = document.getElementById('broadcastTitleInput');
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
    };

    function showInitialOfflineStage() {
        if (state.roomDetail) return;
        streamContainer?.classList.add('offline-stream');
        offlineOverlay?.classList.add('active');
    }

    function syncHostAndLiveControls() {
        const isHost = state.isHost;
        const isLive = state.isLive;

        broadcastBtn?.classList.toggle('hidden', !isHost);
        if (broadcastBtn) {
            const label = broadcastBtn.querySelector('span');
            if (label) label.textContent = isLive ? '直播设置' : '开始直播';
        }
        stopLiveHeaderBtn?.classList.toggle('hidden', !(isHost && isLive));
        offlineStartLiveBtn?.classList.toggle('hidden', !(isHost && !isLive));
    }

    const ws = new RoomWsClient({
        tokenRefresher: () => fetchWsToken(),
    });

    const chat = initChatUI({
        roomId,
        currentUser: {
            name: document.getElementById('username')?.textContent?.trim() || '',
        },
        ws,
        onHostChanged: (newHostId) => {
            state.hostId = newHostId;
            const myId = chat.getCurrentUserId();
            state.isHost = myId !== null && myId === newHostId;
            syncHostAndLiveControls();
        },
        onRoomNameChanged: (newName) => {
            if (broadcastTitleInput && broadcastTitleInput.value !== newName) {
                broadcastTitleInput.value = newName;
            }
            if (offlineRoomTitle) {
                offlineRoomTitle.textContent = newName;
            }
        },
    });

    setupBasicStageAndModalFoundation({});

    async function hydrateRoomState() {
        try {
            const detail = await fetchRoomDetail(roomId);
            state.roomDetail = detail;
            state.hostId = detail?.host_id ?? null;
            state.isHost = Boolean(detail?.hosting);
            state.isLive = Boolean(detail?.is_live);

            if (detail?.host_id !== undefined) {
                chat.setHostId(detail.host_id);
            }
            if (detail?.name) {
                chat.setRoomName(detail.name);
                if (broadcastTitleInput) broadcastTitleInput.value = detail.name;
                if (offlineRoomTitle) offlineRoomTitle.textContent = detail.name;
            }
            if (detail?.member_cnt !== undefined) {
                chat.updateViewerCount(detail.member_cnt);
            }

            applyCoverBackdrop(detail?.cover_url || null);
            streamContainer?.classList.toggle('offline-stream', !state.isLive);
            offlineOverlay?.classList.toggle('active', !state.isLive);
            syncHostAndLiveControls();
        } catch (err) {
            console.error('获取房间详情失败:', err);
            showErrorToast('无法获取房间详情。');
        } finally {
            hideLoadingOverlay();
        }
    }

    ws.on('open', async () => {
        hideToast('#warningToast');
        showSuccessToast('实时聊天连接成功。');
        await hydrateRoomState();
        await chat.refreshViewers();
        const myId = chat.getCurrentUserId();
        if (myId !== null && state.hostId !== null) {
            state.isHost = myId === state.hostId;
            syncHostAndLiveControls();
        }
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

    ws.on('room_cover_updated', (data) => {
        applyCoverBackdrop(data?.cover_url || null);
    });

    ws.on('stream_started', () => {
        state.isLive = true;
        streamContainer?.classList.remove('offline-stream');
        offlineOverlay?.classList.remove('active');
        syncHostAndLiveControls();
    });

    ws.on('stream_ended', () => {
        state.isLive = false;
        streamContainer?.classList.add('offline-stream');
        offlineOverlay?.classList.add('active');
        document.getElementById('liveStatusCapsule')?.classList.add('hidden');
        document.getElementById('statsPopover')?.classList.add('hidden');
        document.getElementById('hostLiveBar')?.classList.add('hidden');
        document.getElementById('obsStageCard')?.classList.add('hidden');
        syncHostAndLiveControls();
    });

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
