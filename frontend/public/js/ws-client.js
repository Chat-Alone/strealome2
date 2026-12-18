/**
 * Room WebSocket client with automatic ws/wss detection, Ping/Pong heartbeat,
 * exponential backoff reconnect, event dispatch (`t: "4"`), and RTC upstream signaling (`t: "5"`).
 */

const HEARTBEAT_INTERVAL_MS = 30000;
const PONG_TIMEOUT_MS = 10000;
const INITIAL_RECONNECT_DELAY_MS = 1000;
const MAX_RECONNECT_DELAY_MS = 30000;

export class RoomWsClient {
    /**
     * @param {object} [options]
     * @param {() => Promise<string>} [options.tokenRefresher] Optional async callback to obtain a fresh gateway token before reconnecting.
     * @param {number} [options.userId] Authenticated user ID used in signal headers (`a`).
     */
    constructor(options = {}) {
        this.ws = null;
        this.roomId = null;
        this.token = null;
        this.userId = typeof options.userId === 'number' ? options.userId : -1;
        this.tokenRefresher = typeof options.tokenRefresher === 'function' ? options.tokenRefresher : null;

        this.listeners = new Map();
        this.manualClose = false;
        this.reconnectAttempts = 0;
        this.reconnectTimerId = null;
        this.heartbeatIntervalId = null;
        this.initialPingTimerId = null;
        this.pongTimeoutId = null;

        this.signalIdCounter = 0;
        this.pingSequenceCounter = 0;
    }

    /**
     * Update the authenticated user ID attached to outgoing frames (`a`).
     * @param {number} userId
     */
    setUserId(userId) {
        if (typeof userId === 'number' && Number.isFinite(userId)) {
            this.userId = userId;
        }
    }

    /**
     * Check whether the underlying WebSocket is currently open.
     * @returns {boolean}
     */
    isConnected() {
        return this.ws !== null && this.ws.readyState === WebSocket.OPEN;
    }

    /**
     * Register a handler for a server event name (`join`, `chat`, `stream_started`, `rtc_offer`, ...)
     * or lifecycle event (`open`, `close`, `error`, `reconnecting`, `*`).
     * @param {string} eventName
     * @param {(data: any, rawSignal?: object) => void} handler
     * @returns {() => void} Unsubscribe function
     */
    on(eventName, handler) {
        if (!this.listeners.has(eventName)) {
            this.listeners.set(eventName, new Set());
        }
        this.listeners.get(eventName).add(handler);
        return () => this.off(eventName, handler);
    }

    /**
     * Remove a previously registered event listener.
     * @param {string} eventName
     * @param {Function} handler
     */
    off(eventName, handler) {
        const set = this.listeners.get(eventName);
        if (!set) return;
        set.delete(handler);
        if (set.size === 0) {
            this.listeners.delete(eventName);
        }
    }

    _emit(eventName, data, rawSignal = null) {
        const handlers = this.listeners.get(eventName);
        if (handlers) {
            for (const fn of handlers) {
                try {
                    fn(data, rawSignal);
                } catch (err) {
                    console.error(`[ws-client] handler error for "${eventName}":`, err);
                }
            }
        }
        if (eventName !== '*' && !eventName.startsWith('ws:')) {
            const wildcard = this.listeners.get('*');
            if (wildcard) {
                for (const fn of wildcard) {
                    try {
                        fn({ ev: eventName, d: data }, rawSignal);
                    } catch (err) {
                        console.error('[ws-client] wildcard handler error:', err);
                    }
                }
            }
        }
    }

    /**
     * Connect to the room chat & RTC signaling WebSocket.
     * @param {string} roomId
     * @param {string} token
     */
    connect(roomId, token) {
        this.roomId = roomId;
        this.token = token;
        this.manualClose = false;
        this._clearReconnectTimer();
        this._openSocket();
    }

    _openSocket() {
        if (!this.roomId || !this.token) {
            return;
        }
        if (
            this.ws &&
            (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)
        ) {
            return;
        }

        const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
        const wsUrl = `${protocol}//${window.location.host}/ws/chat/${encodeURIComponent(this.roomId)}?token=${encodeURIComponent(this.token)}`;
        const socket = new WebSocket(wsUrl);
        this.ws = socket;

        socket.onopen = () => {
            if (this.ws !== socket) return;
            this.reconnectAttempts = 0;
            this._startHeartbeat();
            this._emit('open', { roomId: this.roomId });
        };

        socket.onmessage = (event) => {
            if (this.ws !== socket) return;
            let msg;
            try {
                msg = JSON.parse(event.data);
            } catch (err) {
                console.warn('[ws-client] invalid JSON frame:', err);
                return;
            }

            if (msg?.t === '3') {
                this._clearPongTimeout();
                return;
            }

            if (msg?.t === '4' && msg.p?.ev) {
                this._emit(msg.p.ev, msg.p.d, msg);
            } else if (msg?.p?.ev) {
                // Backward-compatible fallback if `t` omitted in custom messages
                this._emit(msg.p.ev, msg.p.d, msg);
            }
        };

        socket.onerror = (err) => {
            if (this.ws !== socket) return;
            this._emit('error', err);
        };

        socket.onclose = (event) => {
            if (this.ws !== socket) return;
            this._stopHeartbeat();
            this.ws = null;

            const isPongTimeout = event.code === 1000 && event.reason === 'Pong timeout';
            const isNormalClose = event.code === 1000 && !isPongTimeout;
            const isFatalClientError = event.code >= 4000 && event.code < 5000;
            const willReconnect = !this.manualClose && !isNormalClose && !isFatalClientError;

            this._emit('close', {
                code: event.code,
                reason: event.reason,
                wasClean: event.wasClean,
                isPongTimeout,
                isFatalClientError,
                willReconnect,
            });

            if (willReconnect) {
                this._scheduleReconnect();
            }
        };
    }

    /**
     * Send an upstream RTC client signal (`t: "5"`, `{ ev, d: data }`).
     * @param {string} ev One of `rtc_viewer_ready`, `rtc_offer`, `rtc_answer`, `rtc_ice`, `rtc_p2p_failed`
     * @param {object} data Signal payload matching backend `ClientRtcSignal`
     * @returns {boolean}
     */
    sendRtc(ev, data) {
        if (!this.isConnected()) {
            console.warn(`[ws-client] dropped sendRtc("${ev}"): WebSocket is not open`);
            return false;
        }
        const id = ++this.signalIdCounter;
        const frame = {
            id,
            a: this.userId,
            t: '5',
            p: {
                ev,
                d: data,
            },
        };
        try {
            this.ws.send(JSON.stringify(frame));
            return true;
        } catch (err) {
            console.error(`[ws-client] sendRtc("${ev}") failed:`, err);
            return false;
        }
    }

    _sendPing() {
        if (!this.isConnected()) {
            this._stopHeartbeat();
            return;
        }
        const id = ++this.signalIdCounter;
        const sn = ++this.pingSequenceCounter;
        const pingFrame = {
            id,
            a: this.userId,
            t: '2',
            p: { id, sn },
        };

        try {
            this.ws.send(JSON.stringify(pingFrame));
            this._clearPongTimeout();
            this.pongTimeoutId = window.setTimeout(() => {
                if (this.ws && this.ws.readyState === WebSocket.OPEN) {
                    this.ws.close(1000, 'Pong timeout');
                }
            }, PONG_TIMEOUT_MS);
        } catch (err) {
            console.error('[ws-client] ping failed:', err);
            if (this.ws) {
                try {
                    this.ws.close(1000, 'Pong timeout');
                } catch {
                    // ignore
                }
            }
        }
    }

    _startHeartbeat() {
        this._stopHeartbeat();
        this.heartbeatIntervalId = window.setInterval(() => this._sendPing(), HEARTBEAT_INTERVAL_MS);
        this.initialPingTimerId = window.setTimeout(() => this._sendPing(), 1000);
    }

    _stopHeartbeat() {
        if (this.heartbeatIntervalId !== null) {
            clearInterval(this.heartbeatIntervalId);
            this.heartbeatIntervalId = null;
        }
        if (this.initialPingTimerId !== null) {
            clearTimeout(this.initialPingTimerId);
            this.initialPingTimerId = null;
        }
        this._clearPongTimeout();
    }

    _clearPongTimeout() {
        if (this.pongTimeoutId !== null) {
            clearTimeout(this.pongTimeoutId);
            this.pongTimeoutId = null;
        }
    }

    _clearReconnectTimer() {
        if (this.reconnectTimerId !== null) {
            clearTimeout(this.reconnectTimerId);
            this.reconnectTimerId = null;
        }
    }

    _scheduleReconnect() {
        if (this.manualClose || this.reconnectTimerId !== null) return;

        const baseDelay = Math.min(
            INITIAL_RECONNECT_DELAY_MS * Math.pow(2, this.reconnectAttempts),
            MAX_RECONNECT_DELAY_MS,
        );
        const jitter = Math.floor(Math.random() * 400);
        const delayMs = baseDelay + jitter;
        const attempt = ++this.reconnectAttempts;

        this._emit('reconnecting', { attempt, delayMs });

        this.reconnectTimerId = window.setTimeout(async () => {
            this.reconnectTimerId = null;
            if (this.manualClose) return;

            if (this.tokenRefresher) {
                try {
                    const freshToken = await this.tokenRefresher();
                    if (freshToken) {
                        this.token = freshToken;
                    }
                } catch (err) {
                    console.warn('[ws-client] token refresh failed before reconnect:', err);
                }
            }
            if (!this.manualClose) {
                this._openSocket();
            }
        }, delayMs);
    }

    /**
     * Permanently close the WebSocket connection and stop reconnection attempts.
     */
    close() {
        this.manualClose = true;
        this._clearReconnectTimer();
        this._stopHeartbeat();
        if (this.ws) {
            const socket = this.ws;
            this.ws = null;
            try {
                socket.close(1000, 'Client closed');
            } catch {
                // ignore
            }
        }
    }
}
