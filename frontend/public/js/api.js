/**
 * HTTP API client wrappers for Strealome room, chat, cover, OBS, and WebRTC lifecycle endpoints.
 */

async function parseResponse(response) {
    const text = await response.text();
    let data = null;
    if (text) {
        try {
            data = JSON.parse(text);
        } catch {
            data = null;
        }
    }

    if (!response.ok) {
        const message =
            data?.payload?.error ||
            data?.message ||
            data?.error ||
            (text && text.trim()) ||
            `HTTP ${response.status} ${response.statusText}`;
        const err = new Error(message);
        err.status = response.status;
        err.data = data;
        throw err;
    }

    if (data && typeof data === 'object' && 'success' in data) {
        if (!data.success) {
            const message =
                data.payload?.error ||
                data.message ||
                data.error ||
                '请求失败';
            const err = new Error(message);
            err.status = response.status;
            err.data = data;
            throw err;
        }
        return data.payload ?? null;
    }

    return data;
}

async function requestJson(url, options = {}) {
    const headers = new Headers(options.headers || {});
    if (!headers.has('Accept')) {
        headers.set('Accept', 'application/json');
    }
    if (options.body !== undefined && typeof options.body === 'string' && !headers.has('Content-Type')) {
        headers.set('Content-Type', 'application/json');
    }

    const response = await fetch(url, {
        credentials: 'same-origin',
        ...options,
        headers,
    });
    return parseResponse(response);
}

/**
 * Extract the room link ID from `/share/{roomId}`.
 * @returns {string|null}
 */
export function getRoomIdFromUrl() {
    const pathParts = window.location.pathname.split('/');
    if (pathParts.length >= 3 && pathParts[1] === 'share' && pathParts[2]) {
        try {
            return decodeURIComponent(pathParts[2]);
        } catch {
            return pathParts[2];
        }
    }
    return null;
}

/**
 * Fetch the currently authenticated user's profile (`{ username }`).
 */
export async function fetchProfile() {
    return requestJson('/user/profile', { method: 'GET' });
}

/**
 * Fetch full room metadata, active streams, cover URL, and ICE server list.
 * Caller must already be joined to the room via WebSocket.
 */
export async function fetchRoomDetail(roomId) {
    const url = new URL('/room/detail', window.location.origin);
    url.searchParams.set('room', roomId);
    return requestJson(url.toString(), { method: 'GET' });
}

/**
 * Fetch a short-lived WebSocket gateway token (`string`).
 */
export async function fetchWsToken() {
    const payload = await requestJson('/chat/gateway', { method: 'GET' });
    if (!payload?.gateway_token) {
        throw new Error('响应中缺少 WebSocket 令牌');
    }
    return payload.gateway_token;
}

/**
 * Fetch public user info (`{ id, name, created_at }`) for a room member.
 */
export async function fetchUserDetails(roomId, userId) {
    if (
        userId === null ||
        userId === undefined ||
        userId === '' ||
        typeof userId === 'boolean' ||
        (typeof userId === 'string' && userId.trim() === '')
    ) {
        throw new Error(`无效的用户 ID: ${userId}`);
    }
    const numericId = Number(userId);
    if (!Number.isInteger(numericId)) {
        throw new Error(`无效的用户 ID: ${userId}`);
    }
    return requestJson('/room/user', {
        method: 'POST',
        body: JSON.stringify({ room: roomId, user_id: numericId }),
    });
}

/**
 * Fetch the list of online users (`Array<{ id, name, created_at }>`) in a room.
 */
export async function fetchViewersList(roomId) {
    const payload = await requestJson('/room/user_list', {
        method: 'POST',
        body: JSON.stringify({ room: roomId }),
    });
    if (!payload || !Array.isArray(payload.users)) {
        throw new Error('观众列表格式无效');
    }
    return payload.users;
}

/**
 * Send a text chat message to the room.
 */
export async function sendChatMessage(roomId, content) {
    return requestJson('/chat/message', {
        method: 'POST',
        body: JSON.stringify({ room: roomId, content }),
    });
}

/**
 * Update the room name / stream title (host only).
 */
export async function updateRoomName(roomId, name) {
    return requestJson(`/room/${encodeURIComponent(roomId)}/name`, {
        method: 'PUT',
        body: JSON.stringify({ name }),
    });
}

/**
 * Transfer room host ownership to another room member (host only).
 */
export async function transferHost(roomId, targetId) {
    return requestJson('/room/transfer', {
        method: 'POST',
        body: JSON.stringify({ room: roomId, target_id: Number(targetId) }),
    });
}

/**
 * Upload a compressed JPEG/PNG/WebP cover image blob (host only).
 * Returns `{ cover_url }`.
 */
export async function uploadRoomCover(roomId, blob) {
    const response = await fetch(`/room/${encodeURIComponent(roomId)}/cover`, {
        method: 'PUT',
        credentials: 'same-origin',
        headers: {
            'Accept': 'application/json',
            'Content-Type': blob.type || 'application/octet-stream',
        },
        body: blob,
    });
    return parseResponse(response);
}

/**
 * Clear the room cover image (host only).
 * Returns `{ cover_url: null }`.
 */
export async function deleteRoomCover(roomId) {
    return requestJson(`/room/${encodeURIComponent(roomId)}/cover`, {
        method: 'DELETE',
    });
}

/**
 * Fetch the host's current OBS WHIP URL and bearer token.
 * Returns `{ whip_url, bearer_token, expires_at }`.
 */
export async function fetchObsCredentials(roomId) {
    return requestJson(`/room/${encodeURIComponent(roomId)}/obs-credentials`, {
        method: 'GET',
    });
}

/**
 * Revoke the current OBS WHIP token (terminating any active OBS stream) and issue a new one.
 * Returns `{ whip_url, bearer_token, expires_at }`.
 */
export async function resetObsCredentials(roomId) {
    return requestJson(`/room/${encodeURIComponent(roomId)}/obs-credentials/reset`, {
        method: 'POST',
    });
}

function normalizePreferenceBody(opts = {}) {
    const body = {
        preference: opts.preference ?? 'auto',
    };
    const p2pLimit = opts.p2p_max_viewers ?? opts.p2pMaxViewers;
    if (p2pLimit !== undefined && p2pLimit !== null) {
        body.p2p_max_viewers = Number(p2pLimit);
    }
    return body;
}

/**
 * Declare a new browser-published stream and obtain initial Mode A transport assignment.
 * Returns `{ stream_id, transport_mode, whip_url }`.
 */
export async function startBrowserStream(roomId, opts = {}) {
    return requestJson(`/room/${encodeURIComponent(roomId)}/stream/start`, {
        method: 'POST',
        body: JSON.stringify(normalizePreferenceBody(opts)),
    });
}

/**
 * Update Mode A transport preference on a live browser stream.
 * Returns `{ stream_id, transport_mode }`.
 */
export async function updateStreamPreference(roomId, streamId, opts = {}) {
    return requestJson(
        `/room/${encodeURIComponent(roomId)}/stream/${encodeURIComponent(streamId)}/preference`,
        {
            method: 'PATCH',
            body: JSON.stringify(normalizePreferenceBody(opts)),
        },
    );
}

/**
 * Stop the active host stream (`{ stream_id }` optional).
 * Returns `{ stream_id }`.
 */
export async function stopStream(roomId, streamId = null) {
    const payload = streamId ? { stream_id: streamId } : {};
    return requestJson(`/room/${encodeURIComponent(roomId)}/stream/stop`, {
        method: 'POST',
        body: JSON.stringify(payload),
    });
}

/**
 * Log out the current user and clear cached local token.
 */
export async function logout() {
    await requestJson('/user/logout', { method: 'POST' });
    try {
        window.localStorage.removeItem('authToken');
    } catch {
        // Ignore storage restrictions
    }
}
