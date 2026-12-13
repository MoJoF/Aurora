//! Публичный API адаптера для страницы (`COMMUNICATION_V1.md` §8).
//!
//! Ничего не кэширует и не толкует: данные приходят из ядра через адаптер, ошибки — в формате
//! `API_SPECIFICATION.md` §8.

export type ReplyState = 'pending' | 'answered' | 'failed';

export interface Conversation {
  id: string;
  channel: string;
  title: string | null;
  created_at: string;
  last_message_at: string;
}

export interface Message {
  id: string;
  conversation_id: string;
  seq: number;
  author: 'owner' | 'aurora';
  text: string;
  created_at: string;
  reply: ReplyState | null;
  request_id: string | null;
}

export interface UsageRow {
  day: string;
  model: string;
  currency: string;
  requests: number;
  failed: number;
  cost_micro: number;
}

export interface ModelState {
  id: string;
  order: number;
  state: string;
  last_error: string | null;
}

/** Чем Аврора занята сейчас (`COMMUNICATION_V1.md` §8). */
export interface Activity {
  state: 'idle' | 'busy';
  title: string;
  detail: string | null;
  since: string;
}

export interface Status {
  aurora: string;
  models: ModelState[];
  activity: Activity;
  usage: {
    today: UsageRow[];
    last_30_days: UsageRow[];
  };
}

/** Состояние уведомлений и ключ VAPID. */
export interface PushState {
  enabled: boolean;
  public_key: string | null;
}

export interface PushSubscriptionKeys {
  endpoint: string;
  keys: { p256dh: string; auth: string };
}

export interface SessionInfo {
  authenticated: boolean;
  /** "password" — вход владельца включён; "none" — локальная разработка без входа (ADR-0027). */
  mode: 'password' | 'none';
  created_at?: string;
  last_seen_at?: string;
  expires_at?: string;
}

/** Ошибка API с кодом из `API_SPECIFICATION.md` §8. */
export class ApiError extends Error {
  readonly code: string;
  readonly status: number;
  readonly details: unknown;

  constructor(code: string, message: string, status: number, details: unknown) {
    super(message);
    this.name = 'ApiError';
    this.code = code;
    this.status = status;
    this.details = details;
  }

  /** Сессия истекла или не начиналась. */
  get isUnauthorized(): boolean {
    return this.status === 401;
  }

  /** Аврора (ядро) недоступна. */
  get isUnavailable(): boolean {
    return this.status === 503;
  }
}

interface ErrorBody {
  error?: { code?: string; message?: string; details?: unknown };
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const init: RequestInit = { method, credentials: 'same-origin', headers: {} };
  if (body !== undefined) {
    const headers = init.headers as Record<string, string>;
    headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(body);
  }
  let response: Response;
  try {
    response = await fetch(path, init);
  } catch {
    throw new ApiError('NETWORK', 'Нет связи с Авророй', 0, null);
  }
  if (response.status === 204) {
    return undefined as T;
  }
  const text = await response.text();
  let payload: unknown = null;
  if (text.length > 0) {
    try {
      payload = JSON.parse(text);
    } catch {
      payload = null;
    }
  }
  if (!response.ok) {
    const error = (payload as ErrorBody | null)?.error ?? {};
    throw new ApiError(
      error.code ?? 'ERROR',
      error.message ?? `Ошибка ${response.status}`,
      response.status,
      error.details ?? null,
    );
  }
  return (payload as { data: T }).data;
}

export const api = {
  session(): Promise<SessionInfo> {
    return request<SessionInfo>('GET', '/api/v1/session');
  },
  login(password: string, code: string): Promise<void> {
    return request<void>('POST', '/api/v1/session', { password, code });
  },
  logout(): Promise<void> {
    return request<void>('DELETE', '/api/v1/session');
  },
  logoutAll(): Promise<void> {
    return request<void>('DELETE', '/api/v1/sessions');
  },
  conversations(): Promise<Conversation[]> {
    return request<Conversation[]>('GET', '/api/v1/conversations?limit=50');
  },
  createConversation(): Promise<Conversation> {
    return request<Conversation>('POST', '/api/v1/conversations', {});
  },
  renameConversation(id: string, title: string | null): Promise<{ id: string }> {
    return request<{ id: string }>('PATCH', `/api/v1/conversations/${id}`, { title });
  },
  deleteConversation(id: string): Promise<void> {
    return request<void>('DELETE', `/api/v1/conversations/${id}`);
  },
  messages(id: string): Promise<Message[]> {
    return request<Message[]>('GET', `/api/v1/conversations/${id}/messages?limit=200`);
  },
  send(
    id: string,
    text: string,
    clientMessageId: string,
  ): Promise<{ owner_message: Message; reply: Message | null }> {
    return request<{ owner_message: Message; reply: Message | null }>(
      'POST',
      `/api/v1/conversations/${id}/messages`,
      { text, client_message_id: clientMessageId },
    );
  },
  status(): Promise<Status> {
    return request<Status>('GET', '/api/v1/status');
  },
  pushState(): Promise<PushState> {
    return request<PushState>('GET', '/api/v1/push');
  },
  subscribePush(subscription: PushSubscriptionKeys): Promise<void> {
    return request<void>('POST', '/api/v1/push/subscriptions', subscription);
  },
  unsubscribePush(endpoint: string): Promise<void> {
    return request<void>('DELETE', '/api/v1/push/subscriptions', { endpoint });
  },
  unsubscribeAll(): Promise<void> {
    return request<void>('DELETE', '/api/v1/push/subscriptions/all');
  },
};
