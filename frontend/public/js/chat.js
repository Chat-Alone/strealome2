import {
    fetchUserDetails,
    fetchViewersList,
    logout,
    sendChatMessage,
    transferHost,
    updateRoomName,
} from './api.js';

const FONT_STACKS = {
    system: 'apple color emoji, segoe ui emoji, segoe ui symbol, noto color emoji',
    twemoji: '"Twemoji"',
    noto: '"Noto Color Emoji"',
};

const USER_AVATAR_COLORS = [
    'bg-blue-500',
    'bg-green-500',
    'bg-red-500',
    'bg-yellow-500',
    'bg-purple-500',
    'bg-pink-500',
];

const toastTimers = new WeakMap();
const boundToastCloseButtons = new WeakSet();

function resolveElement(target) {
    if (!target) return null;
    if (typeof target === 'string') {
        return target.startsWith('#')
            ? document.querySelector(target)
            : document.getElementById(target);
    }
    return target;
}

/**
 * Format duration in seconds into `HH:MM:SS`.
 * @param {number} seconds
 * @returns {string}
 */
export function formatTime(seconds) {
    const total = Math.max(0, Math.floor(Number(seconds) || 0));
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const s = total % 60;
    return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
}

/**
 * Hide a toast notification element or selector.
 * @param {string|HTMLElement} target
 */
export function hideToast(target) {
    const el = resolveElement(target);
    if (!el) return;
    el.classList.remove('show');
    const timer = toastTimers.get(el);
    if (timer !== undefined) {
        clearTimeout(timer);
        toastTimers.delete(el);
    }
}

/**
 * Show a toast notification element or selector for `duration` ms (`-1` to keep open).
 * @param {string|HTMLElement} target
 * @param {number} [duration=5000]
 */
export function showToast(target, duration = 5000) {
    const el = resolveElement(target);
    if (!el) return;

    const prevTimer = toastTimers.get(el);
    if (prevTimer !== undefined) {
        clearTimeout(prevTimer);
        toastTimers.delete(el);
    }

    el.classList.add('show');

    const closeBtn = el.querySelector('.close-btn');
    if (closeBtn && !boundToastCloseButtons.has(closeBtn)) {
        boundToastCloseButtons.add(closeBtn);
        closeBtn.addEventListener('click', () => hideToast(el));
    }

    if (duration !== -1) {
        const timer = window.setTimeout(() => hideToast(el), duration);
        toastTimers.set(el, timer);
    }
}

/**
 * Display a success toast message.
 * @param {string} message
 * @param {number} [duration=3000]
 */
export function showSuccessToast(message, duration = 3000) {
    const msgEl = document.getElementById('successMessage');
    if (msgEl) msgEl.textContent = message;
    showToast('#successToast', duration);
}

/**
 * Display a warning toast message.
 * @param {string} message
 * @param {number} [duration=5000]
 */
export function showWarningToast(message, duration = 5000) {
    const msgEl = document.getElementById('warningMessage');
    if (msgEl) msgEl.textContent = message;
    showToast('#warningToast', duration);
}

/**
 * Display an error toast message.
 * @param {string} message
 * @param {number} [duration=5000]
 */
export function showErrorToast(message, duration = 5000) {
    const msgEl = document.getElementById('errorMessage');
    if (msgEl) msgEl.textContent = message;
    showToast('#errorToast', duration);
}

function getUserColor(userId) {
    if (typeof userId !== 'number' || Number.isNaN(userId)) {
        return USER_AVATAR_COLORS[0];
    }
    return USER_AVATAR_COLORS[Math.abs(userId) % USER_AVATAR_COLORS.length];
}

function isEmojiOnlyMessage(message) {
    const emojiRegex = /^[\p{Emoji}]+$/u;
    return emojiRegex.test(message) && !/[0-9a-zA-Z]/.test(message) && message.length <= 3;
}

function isLongMessage(message) {
    return message.length > 100;
}

function updateViewportHeight() {
    const vh = window.innerHeight * 0.01;
    document.documentElement.style.setProperty('--vh', `${vh}px`);

    const header = document.querySelector('header');
    const footer = document.querySelector('footer');
    if (header) {
        document.documentElement.style.setProperty('--header-height', `${header.offsetHeight}px`);
    }
    if (footer) {
        document.documentElement.style.setProperty('--footer-height', `${footer.offsetHeight}px`);
    }
}

/**
 * Initialize chat, viewers list, host transfer, room title editor, emoji selector,
 * theme toggle, clipboard copy blocks, keyboard shortcuts, and viewport sizing.
 */
export function initChatUI({
    roomId,
    currentUser = null,
    ws,
    onHostChanged = null,
    onRoomNameChanged = null,
}) {
    const usernameEl = document.getElementById('username');
    let currentUsername =
        currentUser?.name ||
        currentUser?.username ||
        usernameEl?.textContent?.trim() ||
        '';
    let currentLoggedInUserId =
        typeof currentUser?.id === 'number' ? currentUser.id : null;
    let hostUserId = null;
    let unreadCount = 0;
    const cachedUsers = new Map();
    const unsubscribers = [];

    const chatTab = document.getElementById('chatTab');
    const viewersTab = document.getElementById('viewersTab');
    const chatContainer = document.getElementById('chatContainer');
    const viewersContainer = document.getElementById('viewersContainer');
    const chatBadge = document.getElementById('chatBadge');
    const messageInput = document.getElementById('messageInput');
    const sendMessageBtn = document.getElementById('sendMessageBtn');
    const viewersList = document.getElementById('viewersList');
    const totalViewersEl = document.getElementById('totalViewers');
    const viewerCountEl = document.getElementById('viewerCount');
    const roomNameContainer = document.getElementById('roomNameContainer');
    const roomNameSpan = document.getElementById('roomName');

    function isCurrentUserHost() {
        return (
            currentLoggedInUserId !== null &&
            hostUserId !== null &&
            currentLoggedInUserId === hostUserId
        );
    }

    function updateChatBadge() {
        if (!chatBadge) return;
        if (unreadCount > 0) {
            chatBadge.textContent = unreadCount > 99 ? '99+' : String(unreadCount);
            chatBadge.classList.remove('hidden');
        } else {
            chatBadge.classList.add('hidden');
        }
    }

    function notifyNewIncomingMessage() {
        if (!chatContainer) return;
        const hidden =
            chatContainer.classList.contains('hidden') ||
            window.getComputedStyle(chatContainer).display === 'none';
        if (hidden || document.hidden) {
            unreadCount++;
            updateChatBadge();
        }
    }

    function updateViewerCount(count) {
        const numeric = Number(count);
        const formatted = Number.isFinite(numeric) ? numeric.toLocaleString() : '0';
        if (viewerCountEl) viewerCountEl.textContent = formatted;
        if (totalViewersEl) totalViewersEl.textContent = formatted;
    }

    function addMessageToChat(
        message,
        username = null,
        userId = null,
        timestamp = null,
        isHost = false,
    ) {
        if (!chatContainer) return;
        const usernameFinal = username || currentUsername || '匿名用户';
        const userIdFinal = userId ?? currentLoggedInUserId;
        const date = timestamp ? new Date(timestamp) : new Date();
        const timeText = date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
        const initials = usernameFinal.charAt(0).toUpperCase() || '?';
        const safeUserColor = getUserColor(userIdFinal);

        const avatarEl = document.createElement('div');
        avatarEl.className = `flex-shrink-0 w-8 h-8 rounded-full ${safeUserColor} flex items-center justify-center text-white font-medium`;
        avatarEl.textContent = initials;

        const metaEl = document.createElement('div');
        metaEl.className = 'flex items-center gap-2';

        const nameSpan = document.createElement('span');
        nameSpan.className = 'font-medium';
        nameSpan.textContent = usernameFinal;
        metaEl.appendChild(nameSpan);

        if (isHost) {
            const hostBadge = document.createElement('span');
            hostBadge.className =
                'bg-blue-100 dark:bg-blue-900 text-blue-800 dark:text-blue-200 text-xs px-1.5 py-0.5 rounded';
            hostBadge.textContent = 'HOST';
            metaEl.appendChild(hostBadge);
        }

        const timeSpan = document.createElement('span');
        timeSpan.className = 'text-xs text-[var(--text-secondary)]';
        timeSpan.textContent = timeText;
        metaEl.appendChild(timeSpan);

        const rowEl = document.createElement('div');
        rowEl.className = 'message flex gap-2';
        rowEl.appendChild(avatarEl);

        if (isLongMessage(message)) {
            const textInner = document.createElement('div');
            textInner.className = 'p-2 rounded bg-[var(--message-bg)] message-text w-full';
            textInner.textContent = message;

            const wrapper = document.createElement('div');
            wrapper.className = 'message-wrapper collapsed';
            wrapper.appendChild(textInner);

            const toggleBtn = document.createElement('button');
            toggleBtn.type = 'button';
            toggleBtn.className = 'mt-1 text-xs text-[var(--accent-color)]';
            toggleBtn.textContent = 'Show more';
            toggleBtn.addEventListener('click', () => {
                const collapsed = wrapper.classList.toggle('collapsed');
                toggleBtn.textContent = collapsed ? 'Show more' : 'Show less';
            });

            const bodyWrap = document.createElement('div');
            bodyWrap.className = 'mt-1';
            bodyWrap.appendChild(wrapper);
            bodyWrap.appendChild(toggleBtn);

            const contentCol = document.createElement('div');
            contentCol.className = 'flex-grow';
            contentCol.appendChild(metaEl);
            contentCol.appendChild(bodyWrap);
            rowEl.appendChild(contentCol);
        } else {
            const msgSpan = document.createElement('span');
            if (isEmojiOnlyMessage(message)) {
                msgSpan.className = 'emoji-only';
            }
            msgSpan.textContent = message;

            const bubble = document.createElement('div');
            bubble.className = 'p-2 rounded bg-[var(--message-bg)] message-text';
            bubble.appendChild(msgSpan);

            const bubbleWrap = document.createElement('div');
            bubbleWrap.className = 'inline-flex mt-1';
            bubbleWrap.appendChild(bubble);

            const contentCol = document.createElement('div');
            contentCol.appendChild(metaEl);
            contentCol.appendChild(bubbleWrap);
            rowEl.appendChild(contentCol);
        }

        chatContainer.appendChild(rowEl);
        chatContainer.scrollTop = chatContainer.scrollHeight;
    }

    function addSystemMessage(message, timestamp = null) {
        if (!chatContainer) return;
        const date = timestamp ? new Date(timestamp) : new Date();
        const timeText = date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

        const iconEl = document.createElement('i');
        iconEl.className = 'fas fa-info-circle text-[var(--accent-color)]';
        iconEl.setAttribute('aria-hidden', 'true');

        const msgSpan = document.createElement('span');
        msgSpan.textContent = message;

        const timeSpan = document.createElement('span');
        timeSpan.className = 'text-xs opacity-75';
        timeSpan.textContent = timeText;

        const pill = document.createElement('div');
        pill.className =
            'flex items-center gap-2 px-3 py-2 bg-[var(--secondary-bg)] rounded-full text-sm text-[var(--text-secondary)]';
        pill.append(iconEl, msgSpan, timeSpan);

        const wrapper = document.createElement('div');
        wrapper.className = 'message flex justify-center my-3';
        wrapper.appendChild(pill);

        chatContainer.appendChild(wrapper);
        chatContainer.scrollTop = chatContainer.scrollHeight;
    }

    async function getUserDetails(userId) {
        const numericId = typeof userId === 'number' ? userId : parseInt(userId, 10);
        if (Number.isNaN(numericId)) return null;

        if (cachedUsers.has(numericId)) {
            const cached = cachedUsers.get(numericId);
            return {
                ...cached,
                isHost: hostUserId !== null && numericId === hostUserId,
            };
        }
        if (!roomId) return null;

        try {
            const user = await fetchUserDetails(roomId, numericId);
            if (!user || user.id === undefined) return null;
            const detail = {
                id: user.id,
                username: user.name,
                isHost: hostUserId !== null && user.id === hostUserId,
                createdAt: user.created_at,
            };
            cachedUsers.set(user.id, detail);
            return detail;
        } catch (err) {
            console.error('获取用户详情失败:', err);
            return null;
        }
    }

    async function handleTransferOwnership(targetUserId, targetUsername) {
        if (!roomId) {
            showToast('#warningToast');
            return;
        }
        try {
            await transferHost(roomId, targetUserId);
            showSuccessToast(`所有权已成功转移给 ${targetUsername}。`);
            if (!ws?.isConnected()) {
                setHostId(targetUserId);
                onHostChanged?.(targetUserId);
                await refreshViewers();
            }
        } catch (err) {
            console.error('转移所有权失败:', err);
            showErrorToast(err.message || '转移所有权失败。');
        }
    }

    async function refreshViewers() {
        if (!roomId || !viewersList) return [];
        try {
            const users = await fetchViewersList(roomId);
            if (!currentUsername && usernameEl) {
                currentUsername = usernameEl.textContent.trim();
            }
            const self = users.find((u) => u.name === currentUsername);
            if (self) {
                currentLoggedInUserId = self.id;
                ws?.setUserId?.(self.id);
            }

            cachedUsers.clear();
            viewersList.replaceChildren();

            for (const user of users) {
                const isUserHost = hostUserId !== null && user.id === hostUserId;
                cachedUsers.set(user.id, {
                    id: user.id,
                    username: user.name,
                    isHost: isUserHost,
                });

                const initials = (user.name || '?').charAt(0).toUpperCase();
                const safeColor = getUserColor(user.id);

                const avatar = document.createElement('div');
                avatar.className = `w-7 h-7 rounded-full ${safeColor} flex items-center justify-center text-white text-sm font-medium`;
                avatar.textContent = initials;

                const nameEl = document.createElement('span');
                nameEl.title = user.name;
                nameEl.textContent = user.name;

                const left = document.createElement('div');
                left.className = 'flex items-center gap-2';
                left.append(avatar, nameEl);

                const right = document.createElement('div');
                right.className = 'flex items-center gap-1';

                if (isCurrentUserHost() && !isUserHost) {
                    const transferBtn = document.createElement('button');
                    transferBtn.type = 'button';
                    transferBtn.className =
                        'transfer-ownership-btn no-focus ml-1 p-1.5 rounded-md text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--hover-bg)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-color)] focus-visible:ring-offset-1 dark:focus-visible:ring-offset-[var(--primary-bg)] transition-colors';
                    transferBtn.dataset.userid = String(user.id);
                    transferBtn.dataset.username = user.name;
                    transferBtn.title = `转移所有权给 ${user.name}`;
                    transferBtn.setAttribute('aria-label', `将所有权转移给 ${user.name}`);

                    const crownIcon = document.createElement('i');
                    crownIcon.className = 'fas fa-crown w-4 h-4 pointer-events-none';
                    transferBtn.appendChild(crownIcon);
                    right.appendChild(transferBtn);
                }

                const statusBadge = document.createElement('span');
                statusBadge.className = isUserHost
                    ? 'text-xs bg-blue-100 dark:bg-blue-900 text-blue-800 dark:text-blue-200 px-1.5 py-0.5 rounded'
                    : 'text-xs bg-green-100 dark:bg-green-900 text-green-800 dark:text-green-200 px-1.5 py-0.5 rounded';
                statusBadge.textContent = isUserHost ? 'Host' : 'Online';
                right.appendChild(statusBadge);

                const item = document.createElement('div');
                item.className = 'flex items-center justify-between p-2 hover:bg-[var(--hover-bg)] rounded';
                item.append(left, right);
                viewersList.appendChild(item);
            }

            updateViewerCount(users.length);
            updateRoomNameEditability();
            return users;
        } catch (err) {
            console.error('获取观众列表失败:', err);
            showErrorToast(`获取观众列表失败: ${err.message || '网络错误'}`);
            viewersList.replaceChildren();
            const fallback = document.createElement('p');
            fallback.className = 'text-center text-[var(--text-secondary)]';
            fallback.textContent = '无法加载观众列表';
            viewersList.appendChild(fallback);
            updateViewerCount(0);
            return [];
        }
    }

    if (viewersList) {
        const onViewerClick = async (e) => {
            const btn = e.target.closest('.transfer-ownership-btn');
            if (!btn || btn.disabled) return;
            const targetUserId = parseInt(btn.dataset.userid || '', 10);
            const targetUsername = btn.dataset.username || '';
            if (Number.isNaN(targetUserId)) return;

            btn.disabled = true;
            btn.classList.add('opacity-50');
            try {
                await handleTransferOwnership(targetUserId, targetUsername);
            } finally {
                window.setTimeout(() => {
                    btn.disabled = false;
                    btn.classList.remove('opacity-50');
                }, 1000);
            }
        };
        viewersList.addEventListener('click', onViewerClick);
        unsubscribers.push(() => viewersList.removeEventListener('click', onViewerClick));
    }

    // Inline room name editor (host only)
    let isEditingRoomName = false;
    let isSavingRoomName = false;

    function updateRoomNameEditability() {
        if (!roomNameContainer) return;
        const editableClasses = [
            'cursor-pointer',
            'hover:bg-[var(--hover-bg)]',
            'px-2',
            'py-1',
            'rounded-md',
            'transition-colors',
        ];
        if (isCurrentUserHost()) {
            roomNameContainer.classList.add(...editableClasses);
            roomNameContainer.title = '点击修改房间名称（仅房主可用）';
        } else {
            roomNameContainer.classList.remove(...editableClasses);
            roomNameContainer.title = roomNameSpan?.textContent || '房间名称';
            if (isEditingRoomName && !isSavingRoomName) {
                document.querySelectorAll('.room-name-editor').forEach((el) => el.remove());
                roomNameContainer.classList.remove('hidden');
                document.body.classList.remove('mobile-editing');
                isEditingRoomName = false;
            }
        }
    }

    function setRoomName(newName) {
        if (roomNameSpan) {
            roomNameSpan.textContent = newName || '';
            roomNameSpan.title = newName || '';
        }
        if (roomNameContainer && !isCurrentUserHost()) {
            roomNameContainer.title = newName || '房间名称';
        }
    }

    function setHostId(newHostId) {
        hostUserId = typeof newHostId === 'number' ? newHostId : null;
        updateRoomNameEditability();
    }

    if (roomNameContainer && roomNameSpan) {
        const onRoomNameClick = (e) => {
            e.preventDefault();
            e.stopPropagation();

            if (isEditingRoomName || isSavingRoomName || document.querySelector('.room-name-editor')) {
                return;
            }
            if (!isCurrentUserHost()) {
                return;
            }

            isEditingRoomName = true;
            const currentName = roomNameSpan.textContent.trim();
            const isMobile = window.innerWidth <= 768;

            roomNameContainer.classList.add('hidden');
            if (isMobile) {
                document.body.classList.add('mobile-editing');
            }

            const input = document.createElement('input');
            input.type = 'text';
            input.maxLength = 50;
            input.value = currentName;
            input.placeholder = '输入房间名称';
            input.className =
                'text-sm bg-[var(--primary-bg)] border border-[var(--accent-color)] px-2 py-1 rounded focus:outline-none focus:ring-2 focus:ring-[var(--accent-color)] focus:border-transparent min-w-[120px]';

            const saveBtn = document.createElement('button');
            saveBtn.type = 'button';
            saveBtn.className =
                'ml-2 px-2 py-1 text-xs bg-[var(--accent-color)] text-white rounded hover:bg-blue-600 transition-colors focus:outline-none focus:ring-2 focus:ring-[var(--accent-color)]';
            const saveIcon = document.createElement('i');
            saveIcon.className = `fas fa-check ${isMobile ? '' : 'mr-1'}`;
            saveBtn.appendChild(saveIcon);
            if (!isMobile) {
                const saveText = document.createElement('span');
                saveText.className = 'button-text';
                saveText.textContent = '保存';
                saveBtn.appendChild(saveText);
            }

            const cancelBtn = document.createElement('button');
            cancelBtn.type = 'button';
            cancelBtn.className =
                'ml-1 px-2 py-1 text-xs text-[var(--text-secondary)] hover:text-[var(--text-primary)] transition-colors focus:outline-none';
            const cancelIcon = document.createElement('i');
            cancelIcon.className = `fas fa-times ${isMobile ? '' : 'mr-1'}`;
            cancelBtn.appendChild(cancelIcon);
            if (!isMobile) {
                const cancelText = document.createElement('span');
                cancelText.className = 'button-text';
                cancelText.textContent = '取消';
                cancelBtn.appendChild(cancelText);
            }

            const editContainer = document.createElement('div');
            editContainer.className = 'flex items-center room-name-editor';
            editContainer.append(input, saveBtn, cancelBtn);
            roomNameContainer.after(editContainer);

            input.focus();
            input.select();

            function closeEditor() {
                if (!isEditingRoomName) return;
                document.removeEventListener('click', onOutsideClick);
                editContainer.remove();
                roomNameContainer.classList.remove('hidden');
                document.body.classList.remove('mobile-editing');
                isEditingRoomName = false;
                isSavingRoomName = false;
            }

            async function saveName() {
                if (isSavingRoomName) return;
                const newName = input.value.trim();
                if (!newName) {
                    showWarningToast('房间名称不能为空');
                    input.focus();
                    return;
                }
                if (newName === currentName) {
                    closeEditor();
                    return;
                }
                if (newName.length > 50) {
                    showWarningToast('房间名称不能超过50个字符');
                    input.focus();
                    return;
                }

                isSavingRoomName = true;
                saveBtn.disabled = true;
                cancelBtn.disabled = true;
                input.disabled = true;
                saveIcon.className = `fas fa-spinner fa-spin ${isMobile ? '' : 'mr-1'}`;

                try {
                    await updateRoomName(roomId, newName);
                    setRoomName(newName);
                    showSuccessToast('房间名称已更新');
                    onRoomNameChanged?.(newName);
                    isSavingRoomName = false;
                    closeEditor();
                } catch (err) {
                    console.error('更新房间名称失败:', err);
                    showErrorToast(`更新失败: ${err.message}`);
                    isSavingRoomName = false;
                    saveIcon.className = `fas fa-check ${isMobile ? '' : 'mr-1'}`;
                    saveBtn.disabled = false;
                    cancelBtn.disabled = false;
                    input.disabled = false;
                    input.focus();
                }
            }

            function onOutsideClick(ev) {
                if (!isSavingRoomName && !editContainer.contains(ev.target)) {
                    closeEditor();
                }
            }

            input.addEventListener('keydown', (ev) => {
                if (ev.key === 'Enter') {
                    ev.preventDefault();
                    saveName();
                } else if (ev.key === 'Escape') {
                    ev.preventDefault();
                    if (!isSavingRoomName) closeEditor();
                }
            });
            saveBtn.addEventListener('click', (ev) => {
                ev.preventDefault();
                saveName();
            });
            cancelBtn.addEventListener('click', (ev) => {
                ev.preventDefault();
                if (!isSavingRoomName) closeEditor();
            });

            window.setTimeout(() => {
                if (isEditingRoomName) {
                    document.addEventListener('click', onOutsideClick);
                }
            }, 0);
        };
        roomNameContainer.addEventListener('click', onRoomNameClick);
        unsubscribers.push(() => roomNameContainer.removeEventListener('click', onRoomNameClick));
    }

    // Send chat message
    async function handleSendMessage() {
        if (!messageInput || !sendMessageBtn) return;
        const content = messageInput.value.trim();
        if (!content) return;

        if (!roomId || currentLoggedInUserId === null) {
            const detail = !roomId ? '房间ID未定义' : '无法获取当前用户信息';
            showErrorToast(`无法发送消息，${detail}。`);
            return;
        }

        addMessageToChat(
            content,
            currentUsername || null,
            currentLoggedInUserId,
            new Date().toISOString(),
            isCurrentUserHost(),
        );
        messageInput.value = '';
        messageInput.focus();

        sendMessageBtn.disabled = true;
        sendMessageBtn.classList.add('opacity-50');
        try {
            await sendChatMessage(roomId, content);
        } catch (err) {
            console.error('发送消息失败:', err);
            showErrorToast(err.message || '消息发送失败，请检查网络连接。');
            if (messageInput.value === '') {
                messageInput.value = content;
            }
        } finally {
            sendMessageBtn.disabled = false;
            sendMessageBtn.classList.remove('opacity-50');
        }
    }

    if (sendMessageBtn) {
        sendMessageBtn.addEventListener('click', handleSendMessage);
        unsubscribers.push(() => sendMessageBtn.removeEventListener('click', handleSendMessage));
    }
    if (messageInput) {
        const onInputKeydown = (e) => {
            if (e.key === 'Enter' && !e.isComposing) {
                e.preventDefault();
                handleSendMessage();
            }
        };
        messageInput.addEventListener('keydown', onInputKeydown);
        unsubscribers.push(() => messageInput.removeEventListener('keydown', onInputKeydown));
    }

    // Chat / Viewers tab switching
    if (chatTab && viewersTab && chatContainer && viewersContainer) {
        const onChatTabClick = () => {
            chatTab.classList.add('tab-active');
            chatTab.classList.remove('text-[var(--text-secondary)]');
            chatTab.setAttribute('aria-selected', 'true');

            viewersTab.classList.remove('tab-active');
            viewersTab.classList.add('text-[var(--text-secondary)]');
            viewersTab.setAttribute('aria-selected', 'false');

            chatContainer.classList.remove('hidden');
            viewersContainer.classList.add('hidden');
            unreadCount = 0;
            updateChatBadge();
        };

        const onViewersTabClick = () => {
            viewersTab.classList.add('tab-active');
            viewersTab.classList.remove('text-[var(--text-secondary)]');
            viewersTab.setAttribute('aria-selected', 'true');

            chatTab.classList.remove('tab-active');
            chatTab.classList.add('text-[var(--text-secondary)]');
            chatTab.setAttribute('aria-selected', 'false');

            viewersContainer.classList.remove('hidden');
            chatContainer.classList.add('hidden');
        };

        chatTab.addEventListener('click', onChatTabClick);
        viewersTab.addEventListener('click', onViewersTabClick);
        unsubscribers.push(() => {
            chatTab.removeEventListener('click', onChatTabClick);
            viewersTab.removeEventListener('click', onViewersTabClick);
        });
    }

    // Visibility unread reset
    const onVisibilityChange = () => {
        if (!document.hidden && chatContainer && !chatContainer.classList.contains('hidden')) {
            unreadCount = 0;
            updateChatBadge();
        }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    unsubscribers.push(() => document.removeEventListener('visibilitychange', onVisibilityChange));

    // Theme toggle
    const themeToggle = document.getElementById('themeToggle');
    const themeIcon = document.getElementById('themeIcon');
    if (themeIcon) {
        if (document.documentElement.classList.contains('dark')) {
            themeIcon.classList.remove('fa-moon');
            themeIcon.classList.add('fa-sun');
        } else {
            themeIcon.classList.remove('fa-sun');
            themeIcon.classList.add('fa-moon');
        }
    }
    if (themeToggle) {
        const onThemeToggle = () => {
            const isDark = document.documentElement.classList.toggle('dark');
            try {
                localStorage.setItem('theme', isDark ? 'dark' : 'light');
            } catch {
                // ignore
            }
            if (themeIcon) {
                themeIcon.classList.toggle('fa-sun', isDark);
                themeIcon.classList.toggle('fa-moon', !isDark);
            }
        };
        themeToggle.addEventListener('click', onThemeToggle);
        unsubscribers.push(() => themeToggle.removeEventListener('click', onThemeToggle));
    }

    // Emoji font style selector
    const emojiSelectorBtn = document.getElementById('emojiSelectorBtn');
    const emojiSelectorDropdown = document.getElementById('emojiSelectorDropdown');
    const emojiSelectorContainer = document.getElementById('emojiSelectorContainer');

    function setEmojiStyle(style) {
        if (!FONT_STACKS[style]) return;
        document.documentElement.style.setProperty('--emoji-font', FONT_STACKS[style]);
        try {
            localStorage.setItem('emojiStyle', style);
        } catch {
            // ignore
        }
        if (emojiSelectorDropdown) {
            emojiSelectorDropdown.querySelectorAll('.emoji-option').forEach((opt) => {
                const active = opt.dataset.style === style;
                opt.classList.toggle('font-bold', active);
                opt.classList.toggle('text-[var(--accent-color)]', active);
            });
        }
    }

    setEmojiStyle(localStorage.getItem('emojiStyle') || 'noto');

    if (emojiSelectorBtn && emojiSelectorDropdown && emojiSelectorContainer) {
        const onEmojiBtnClick = (e) => {
            e.stopPropagation();
            const isOpen = !emojiSelectorDropdown.classList.contains('hidden');
            emojiSelectorDropdown.classList.toggle('hidden', isOpen);
            emojiSelectorBtn.setAttribute('aria-expanded', String(!isOpen));
        };
        const onEmojiDropdownClick = (e) => {
            const opt = e.target.closest('.emoji-option');
            if (!opt) return;
            e.preventDefault();
            setEmojiStyle(opt.dataset.style);
            emojiSelectorDropdown.classList.add('hidden');
            emojiSelectorBtn.setAttribute('aria-expanded', 'false');
        };
        const onDocClickEmoji = (e) => {
            if (!emojiSelectorContainer.contains(e.target)) {
                emojiSelectorDropdown.classList.add('hidden');
                emojiSelectorBtn.setAttribute('aria-expanded', 'false');
            }
        };

        emojiSelectorBtn.addEventListener('click', onEmojiBtnClick);
        emojiSelectorDropdown.addEventListener('click', onEmojiDropdownClick);
        document.addEventListener('click', onDocClickEmoji);
        unsubscribers.push(() => {
            emojiSelectorBtn.removeEventListener('click', onEmojiBtnClick);
            emojiSelectorDropdown.removeEventListener('click', onEmojiDropdownClick);
            document.removeEventListener('click', onDocClickEmoji);
        });
    }

    // Delegated copy-block click handler (`[data-copy]`)
    const onCopyClick = async (e) => {
        const copyEl = e.target.closest('[data-copy]');
        if (!copyEl) return;
        const textToCopy = copyEl.getAttribute('data-copy');
        if (!textToCopy) {
            showWarningToast('没有可复制的内容');
            return;
        }
        if (!navigator.clipboard) {
            showErrorToast('您的浏览器不支持自动复制功能。');
            return;
        }
        try {
            await navigator.clipboard.writeText(textToCopy);
            showSuccessToast('已复制到剪贴板');
            const icon = copyEl.querySelector('.copy-icon');
            if (icon) {
                icon.classList.remove('fa-copy');
                icon.classList.add('fa-check', 'text-green-500');
                window.setTimeout(() => {
                    icon.classList.remove('fa-check', 'text-green-500');
                    icon.classList.add('fa-copy');
                }, 2000);
            }
        } catch (err) {
            showErrorToast(`复制失败: ${err?.message || err}`);
        }
    };
    document.addEventListener('click', onCopyClick);
    unsubscribers.push(() => document.removeEventListener('click', onCopyClick));

    // Logout button
    const logoutBtn = document.getElementById('logoutBtn');
    if (logoutBtn) {
        const onLogout = async () => {
            try {
                await logout();
                window.location.href = '/';
            } catch (err) {
                showErrorToast(`登出失败: ${err.message}`);
            }
        };
        logoutBtn.addEventListener('click', onLogout);
        unsubscribers.push(() => logoutBtn.removeEventListener('click', onLogout));
    }

    // Keyboard shortcuts (`M`, `F`, `P`, `ArrowUp/ArrowDown`, `?`, `ESC`) & focus styling
    document.body.classList.add('keyboard-navigation');
    const keyboardHint = document.getElementById('keyboardHint');
    let keyboardHintTimer = null;

    const onGlobalKeydown = (e) => {
        if (e.key === 'Escape') {
            if (keyboardHint?.classList.contains('show')) {
                keyboardHint.classList.remove('show');
            }
            if (emojiSelectorDropdown && !emojiSelectorDropdown.classList.contains('hidden')) {
                emojiSelectorDropdown.classList.add('hidden');
                emojiSelectorBtn?.setAttribute('aria-expanded', 'false');
                emojiSelectorBtn?.focus();
            }
            return;
        }

        const isTyping = Boolean(e.target?.closest?.('input, textarea, select, [contenteditable="true"]'));
        if (isTyping) return;

        if (e.key === '?') {
            e.preventDefault();
            if (keyboardHint) {
                keyboardHint.classList.add('show');
                clearTimeout(keyboardHintTimer);
                keyboardHintTimer = window.setTimeout(() => {
                    keyboardHint.classList.remove('show');
                }, 3000);
            }
            return;
        }

        const modalOpen = Boolean(
            document.getElementById('broadcastModal') &&
                !document.getElementById('broadcastModal').classList.contains('hidden'),
        );
        if (modalOpen) return;

        const volumeSlider = document.getElementById('volumeSlider');
        switch (e.key) {
            case ' ':
                if (e.target?.id === 'streamVideo') {
                    e.preventDefault();
                }
                break;
            case 'f':
            case 'F':
                e.preventDefault();
                document.getElementById('fullscreenBtn')?.click();
                break;
            case 'm':
            case 'M':
                e.preventDefault();
                document.getElementById('muteBtn')?.click();
                break;
            case 'p':
            case 'P':
                e.preventDefault();
                document.getElementById('pipBtn')?.click();
                break;
            case 'ArrowUp':
                if (volumeSlider) {
                    e.preventDefault();
                    const nextUp = Math.min(100, (parseInt(volumeSlider.value, 10) || 0) + 10);
                    volumeSlider.value = String(nextUp);
                    volumeSlider.dispatchEvent(new Event('input', { bubbles: true }));
                }
                break;
            case 'ArrowDown':
                if (volumeSlider) {
                    e.preventDefault();
                    const nextDown = Math.max(0, (parseInt(volumeSlider.value, 10) || 0) - 10);
                    volumeSlider.value = String(nextDown);
                    volumeSlider.dispatchEvent(new Event('input', { bubbles: true }));
                }
                break;
        }
    };
    document.addEventListener('keydown', onGlobalKeydown);
    unsubscribers.push(() => document.removeEventListener('keydown', onGlobalKeydown));

    // Prevent browser pinch-zoom via Ctrl+wheel
    const onWheel = (e) => {
        if (e.ctrlKey) e.preventDefault();
    };
    window.addEventListener('wheel', onWheel, { passive: false });
    unsubscribers.push(() => window.removeEventListener('wheel', onWheel));

    // Mobile viewport height tracking
    updateViewportHeight();
    const onOrientationChange = () => window.setTimeout(updateViewportHeight, 100);
    window.addEventListener('resize', updateViewportHeight);
    window.addEventListener('orientationchange', onOrientationChange);
    unsubscribers.push(() => {
        window.removeEventListener('resize', updateViewportHeight);
        window.removeEventListener('orientationchange', onOrientationChange);
    });

    // Focus indicator class on interactive elements
    const onFocusIn = (e) => {
        if (e.target?.matches?.('button, input, [tabindex="0"]')) {
            e.target.classList.add('focused');
        }
    };
    const onFocusOut = (e) => {
        if (e.target?.classList?.contains('focused')) {
            e.target.classList.remove('focused');
        }
    };
    document.addEventListener('focusin', onFocusIn);
    document.addEventListener('focusout', onFocusOut);
    unsubscribers.push(() => {
        document.removeEventListener('focusin', onFocusIn);
        document.removeEventListener('focusout', onFocusOut);
    });

    // WebSocket chat & membership event bindings
    if (ws) {
        unsubscribers.push(
            ws.on('join', async (eventData) => {
                if (eventData?.capacity !== undefined) {
                    updateViewerCount(eventData.capacity);
                }
                const detail = await getUserDetails(eventData?.user_id);
                if (detail) {
                    addSystemMessage(`${detail.username} 加入了直播间！`);
                } else if (eventData?.user_id !== undefined) {
                    addSystemMessage(`一位用户（ID: ${eventData.user_id}）加入了直播间！`);
                }
                await refreshViewers();
            }),
        );

        unsubscribers.push(
            ws.on('leave', async (eventData) => {
                if (eventData?.capacity !== undefined) {
                    updateViewerCount(eventData.capacity);
                }
                const detail = await getUserDetails(eventData?.user_id);
                if (detail) {
                    addSystemMessage(`${detail.username} 离开了直播间。`);
                } else if (eventData?.user_id !== undefined) {
                    addSystemMessage(`一位用户（ID: ${eventData.user_id}）离开了直播间。`);
                }
                await refreshViewers();
            }),
        );

        unsubscribers.push(
            ws.on('chat', async (eventData) => {
                if (
                    eventData?.author_id === undefined ||
                    !eventData?.content ||
                    !eventData?.created_at
                ) {
                    return;
                }
                if (eventData.author_id === currentLoggedInUserId) {
                    return;
                }
                const detail = await getUserDetails(eventData.author_id);
                const authorUsername = detail ? detail.username : `用户 ${eventData.author_id}`;
                const authorIsHost = hostUserId !== null && eventData.author_id === hostUserId;
                addMessageToChat(
                    eventData.content,
                    authorUsername,
                    eventData.author_id,
                    eventData.created_at,
                    authorIsHost,
                );
                notifyNewIncomingMessage();
            }),
        );

        unsubscribers.push(
            ws.on('transfer', async (eventData) => {
                if (eventData?.host_id === undefined) return;
                const newHostId = eventData.host_id;
                const oldHostId = hostUserId;
                setHostId(newHostId);

                const [oldDetail, newDetail] = await Promise.all([
                    oldHostId !== null ? getUserDetails(oldHostId) : Promise.resolve(null),
                    getUserDetails(newHostId),
                ]);
                const oldName = oldDetail ? oldDetail.username : `用户 ${oldHostId}`;
                const newName = newDetail ? newDetail.username : `用户 ${newHostId}`;
                addSystemMessage(`${oldName} 已将直播间所有权转移给 ${newName}。`);

                await refreshViewers();
                onHostChanged?.(newHostId);
            }),
        );

        unsubscribers.push(
            ws.on('room_name_updated', (eventData) => {
                if (!eventData || eventData.new_name === undefined) return;
                const newName = eventData.new_name;
                const updaterName = eventData.updater_name || '房主';
                setRoomName(newName);
                addSystemMessage(`${updaterName} 将房间名称更改为: ${newName}`);
                onRoomNameChanged?.(newName);
            }),
        );
    }

    return {
        refreshViewers,
        setHostId,
        setRoomName,
        addSystemMessage,
        updateViewerCount,
        getCurrentUserId: () => currentLoggedInUserId,
        getHostId: () => hostUserId,
        destroy() {
            for (const unsub of unsubscribers) {
                try {
                    unsub();
                } catch {
                    // ignore
                }
            }
            unsubscribers.length = 0;
        },
    };
}
