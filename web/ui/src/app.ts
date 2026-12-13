//! Страница чата и состояния (`COMMUNICATION_V1.md` §8, §8.1).
//!
//! Без фреймворка: DOM собирается явно, текст сообщений выводится только через `textContent` (без разбора
//! HTML и Markdown). Данные приходят из публичного API адаптера; страница ничего не хранит.

import {
  ApiError,
  api,
  type Activity,
  type Conversation,
  type Message,
  type Status,
  type UsageRow,
} from './api.js';

type ViewName = 'login' | 'chat' | 'status';

const $ = <T extends HTMLElement>(id: string): T => {
  const node = document.getElementById(id);
  if (node === null) {
    throw new Error(`нет элемента #${id}`);
  }
  return node as T;
};

const views: Record<ViewName, HTMLElement> = {
  login: $('login-view'),
  chat: $('chat-view'),
  status: $('status-view'),
};

const loginForm = $<HTMLFormElement>('login-form');
const loginError = $('login-error');
const loginSubmit = $<HTMLButtonElement>('login-submit');
const passwordInput = $<HTMLInputElement>('password');
const codeInput = $<HTMLInputElement>('code');

const conversationList = $<HTMLUListElement>('conversation-list');
const conversationsEmpty = $('conversations-empty');
const sidebar = $('conversations');
const messagesBox = $('messages');
const chatEmpty = $('chat-empty');
const composer = $<HTMLFormElement>('composer');
const messageText = $<HTMLTextAreaElement>('message-text');
const sendButton = $<HTMLButtonElement>('send');
const chatStatus = $('chat-status');
const chatError = $('chat-error');

const statusAurora = $('status-aurora');
const statusNow = $('status-now');
const activityBar = $('activity');
const activityText = $('activity-text');
const activityDetail = $('activity-detail');
const statusModels = $<HTMLUListElement>('status-models');
const usageToday = $<HTMLTableElement>('usage-today');
const usageMonth = $<HTMLTableElement>('usage-month');
const statusError = $('status-error');
const pushStateText = $('push-state');
const pushEnable = $<HTMLButtonElement>('push-enable');
const pushDisable = $<HTMLButtonElement>('push-disable');
const pushDisableAll = $<HTMLButtonElement>('push-disable-all');
const pushError = $('push-error');

const installBanner = $('install-banner');
const installButton = $<HTMLButtonElement>('install');
const updateBanner = $('update-banner');
const toastBox = $('toast');

let currentConversationId: string | null = null;
let sending = false;
let authMode: 'password' | 'none' = 'password';
let activityTimer: number | undefined;
let toastTimer: number | undefined;
let deferredInstall: Event & { prompt?: () => Promise<void> } | null = null;

// ------------------------------------------------------------------------------------------------------------
// Общие помощники
// ------------------------------------------------------------------------------------------------------------

function show(view: ViewName): void {
  for (const [name, node] of Object.entries(views)) {
    node.hidden = name !== view;
  }
  if (view !== 'chat') {
    sidebar.classList.remove('open');
  }
}

function setText(node: HTMLElement, text: string | null): void {
  node.hidden = text === null;
  node.textContent = text ?? '';
}

function toast(text: string): void {
  toastBox.textContent = text;
  toastBox.hidden = false;
  if (toastTimer !== undefined) {
    window.clearTimeout(toastTimer);
  }
  toastTimer = window.setTimeout(() => {
    toastBox.hidden = true;
  }, 2500);
}

function formatTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  const time = date.toLocaleTimeString('ru-RU', { hour: '2-digit', minute: '2-digit' });
  if (sameDay) {
    return time;
  }
  const day = date.toLocaleDateString('ru-RU', { day: '2-digit', month: '2-digit' });
  return `${day} ${time}`;
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className !== undefined) {
    node.className = className;
  }
  if (text !== undefined) {
    node.textContent = text;
  }
  return node;
}

/** Сессия истекла: возвращает к входу и показывает причину. */
function requireLogin(message: string | null): void {
  if (activityTimer !== undefined) {
    window.clearInterval(activityTimer);
    activityTimer = undefined;
  }
  setText(loginError, message);
  passwordInput.value = '';
  codeInput.value = '';
  show('login');
  passwordInput.focus();
}

/** Общая обработка ошибок API: `true` — обработано (сессия истекла). */
function handleAuthError(error: unknown): boolean {
  if (error instanceof ApiError && error.isUnauthorized) {
    requireLogin('Сессия истекла — войдите заново.');
    return true;
  }
  return false;
}

function describe(error: unknown): string {
  if (error instanceof ApiError) {
    return error.message;
  }
  return 'Неизвестная ошибка';
}

// ------------------------------------------------------------------------------------------------------------
// Вход
// ------------------------------------------------------------------------------------------------------------

function loginErrorMessage(error: ApiError): string {
  if (error.status === 401) {
    return 'Неверный пароль или код.';
  }
  if (error.status === 429) {
    const details = error.details as { retry_after_secs?: number } | null;
    const seconds = details?.retry_after_secs;
    return seconds !== undefined
      ? `Слишком много неудачных попыток. Повторите через ${seconds} с.`
      : 'Слишком много неудачных попыток. Попробуйте позже.';
  }
  if (error.status === 409) {
    return 'Вход ещё не настроен. Владельцу нужно выполнить на сервере: aurora-web owner init.';
  }
  if (error.status === 403) {
    return 'Запрос отклонён: страница открыта не по адресу из конфигурации.';
  }
  if (error.status === 0) {
    return 'Нет связи с Авророй. Проверьте подключение к сети.';
  }
  if (error.isUnavailable) {
    return 'Аврора недоступна: ядро не отвечает.';
  }
  return error.message;
}

async function submitLogin(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  setText(loginError, null);
  loginSubmit.disabled = true;
  try {
    await api.login(passwordInput.value, codeInput.value.trim());
    passwordInput.value = '';
    codeInput.value = '';
    await openChat();
  } catch (error) {
    if (error instanceof ApiError) {
      setText(loginError, loginErrorMessage(error));
    } else {
      setText(loginError, 'Вход не выполнен.');
    }
    codeInput.value = '';
    codeInput.focus();
  } finally {
    loginSubmit.disabled = false;
  }
}

// ------------------------------------------------------------------------------------------------------------
// Диалоги
// ------------------------------------------------------------------------------------------------------------

async function openChat(): Promise<void> {
  show('chat');
  setText(chatError, null);
  await loadConversations();
  if (currentConversationId !== null) {
    await selectConversation(currentConversationId);
  }
  if (activityTimer !== undefined) {
    window.clearInterval(activityTimer);
  }
  activityTimer = window.setInterval(() => {
    if (!document.hidden) {
      void refreshActivity();
    }
  }, 5000);
  await refreshActivity();
}

/** Показывает, чем Аврора занята сейчас (опрос состояния ядра). */
async function refreshActivity(): Promise<void> {
  try {
    const status = await api.status();
    renderActivity(status.activity);
  } catch (error) {
    if (handleAuthError(error)) {
      return;
    }
    // Ядро недоступно — оставляем последнее известное состояние, панель не мигает.
  }
}

function renderActivity(activity: Activity): void {
  const busy = activity.state === 'busy';
  activityBar.classList.toggle('busy', busy);
  activityText.textContent = activity.title;
  activityDetail.textContent = activity.detail ?? '';
  statusNow.textContent =
    activity.detail === null ? activity.title : `${activity.title} — ${activity.detail}`;
}

async function loadConversations(): Promise<void> {
  try {
    const conversations = await api.conversations();
    renderConversations(conversations);
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(chatError, `Не удалось загрузить диалоги: ${describe(error)}`);
    }
  }
}

function renderConversations(conversations: Conversation[]): void {
  conversationList.replaceChildren();
  conversationsEmpty.hidden = conversations.length > 0;
  for (const conversation of conversations) {
    const item = el('li');
    item.dataset.id = conversation.id;
    if (conversation.id === currentConversationId) {
      item.classList.add('active');
    }
    const title = el('span', 'title', conversation.title ?? 'Без названия');
    const time = el('span', 'time', formatTime(conversation.last_message_at));
    const actions = el('span', 'row-actions');
    const rename = el('button', 'link', 'Переименовать');
    rename.type = 'button';
    rename.addEventListener('click', (event) => {
      event.stopPropagation();
      void renameConversation(conversation);
    });
    const remove = el('button', 'link danger', 'Удалить');
    remove.type = 'button';
    remove.addEventListener('click', (event) => {
      event.stopPropagation();
      void deleteConversation(conversation);
    });
    actions.append(rename, remove);
    item.append(title, time, actions);
    item.addEventListener('click', () => {
      void selectConversation(conversation.id);
      sidebar.classList.remove('open');
    });
    conversationList.append(item);
  }
}

async function selectConversation(id: string): Promise<void> {
  currentConversationId = id;
  for (const item of conversationList.children) {
    item.classList.toggle('active', (item as HTMLElement).dataset.id === id);
  }
  await loadMessages(id);
  composer.hidden = false;
  chatEmpty.hidden = true;
  messageText.focus();
}

async function loadMessages(id: string): Promise<void> {
  try {
    const messages = await api.messages(id);
    renderMessages(messages);
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(chatError, `Не удалось загрузить переписку: ${describe(error)}`);
    }
  }
}

function renderMessages(messages: Message[]): void {
  messagesBox.replaceChildren();
  messagesBox.hidden = messages.length === 0;
  for (const message of messages) {
    const node = el('div', `message ${message.author}`);
    const meta = el(
      'div',
      'meta',
      `${message.author === 'aurora' ? 'Аврора' : 'Вы'} · ${formatTime(message.created_at)}`,
    );
    const text = el('div', 'text', message.text);
    node.append(meta, text);
    if (message.author === 'owner' && message.reply === 'failed') {
      const retry = el('button', 'retry', 'Отправить ещё раз');
      retry.type = 'button';
      retry.addEventListener('click', () => {
        void sendText(message.text);
      });
      node.append(retry);
    }
    if (message.author === 'owner' && message.reply === 'pending') {
      node.append(el('div', 'meta', 'Ждёт ответа…'));
    }
    messagesBox.append(node);
  }
  messagesBox.scrollTop = messagesBox.scrollHeight;
}

async function newConversation(): Promise<void> {
  try {
    const conversation = await api.createConversation();
    currentConversationId = conversation.id;
    await loadConversations();
    await selectConversation(conversation.id);
    sidebar.classList.remove('open');
  } catch (error) {
    if (!handleAuthError(error)) {
      toast(`Не удалось создать диалог: ${describe(error)}`);
    }
  }
}

async function renameConversation(conversation: Conversation): Promise<void> {
  const title = window.prompt('Название диалога', conversation.title ?? '');
  if (title === null) {
    return;
  }
  try {
    await api.renameConversation(conversation.id, title.trim() === '' ? null : title.trim());
    await loadConversations();
  } catch (error) {
    if (!handleAuthError(error)) {
      toast(`Не удалось переименовать: ${describe(error)}`);
    }
  }
}

async function deleteConversation(conversation: Conversation): Promise<void> {
  if (!window.confirm('Удалить диалог вместе со всей перепиской?')) {
    return;
  }
  try {
    await api.deleteConversation(conversation.id);
    if (currentConversationId === conversation.id) {
      currentConversationId = null;
      messagesBox.replaceChildren();
      composer.hidden = true;
      chatEmpty.hidden = false;
    }
    await loadConversations();
    toast('Диалог удалён');
  } catch (error) {
    if (!handleAuthError(error)) {
      toast(`Не удалось удалить: ${describe(error)}`);
    }
  }
}

// ------------------------------------------------------------------------------------------------------------
// Отправка сообщения
// ------------------------------------------------------------------------------------------------------------

function sendErrorText(error: ApiError): string {
  if (error.status === 503) {
    const details = error.details as { reason?: string } | null;
    switch (details?.reason) {
      case 'balance':
        return 'Аврора не может ответить: на балансе модели нет средств.';
      case 'authentication':
        return 'Аврора не может ответить: ключ модели не принят.';
      case 'unavailable':
        return 'Модель недоступна, ответ не получен. Сообщение сохранено — попробуйте ещё раз.';
      case 'core':
        return 'Аврора недоступна: ядро не отвечает.';
      case 'aurora':
        return 'Аврора не может ответить: её данные не загружены.';
      default:
        return error.message;
    }
  }
  if (error.status === 409) {
    return 'Аврора ещё отвечает на предыдущее сообщение этого диалога. Подождите.';
  }
  if (error.status === 422) {
    return 'Сообщение не принято: проверьте текст (до 32 000 символов).';
  }
  return error.message;
}

function setSending(value: boolean): void {
  sending = value;
  sendButton.disabled = value;
  messageText.disabled = value;
  chatStatus.hidden = !value;
}

async function sendText(text: string): Promise<void> {
  if (currentConversationId === null || sending) {
    return;
  }
  const id = currentConversationId;
  setText(chatError, null);
  setSending(true);
  try {
    await api.send(id, text, crypto.randomUUID());
    await loadMessages(id);
    await loadConversations();
  } catch (error) {
    if (handleAuthError(error)) {
      return;
    }
    if (error instanceof ApiError) {
      setText(chatError, sendErrorText(error));
    } else {
      setText(chatError, 'Сообщение не отправлено.');
    }
    await loadMessages(id).catch(() => undefined);
  } finally {
    setSending(false);
    void refreshActivity();
    messageText.focus();
  }
}

async function submitMessage(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const text = messageText.value.trim();
  if (text === '' || sending) {
    return;
  }
  // Диалога ещё нет — создаём и отправляем в него (кнопка «Отправить» работает сразу).
  if (currentConversationId === null) {
    try {
      const conversation = await api.createConversation();
      currentConversationId = conversation.id;
      await loadConversations();
      chatEmpty.hidden = true;
      composer.hidden = false;
    } catch (error) {
      if (!handleAuthError(error)) {
        setText(chatError, `Не удалось создать диалог: ${describe(error)}`);
      }
      return;
    }
  }
  messageText.value = '';
  messageText.style.height = 'auto';
  await sendText(text);
}

// ------------------------------------------------------------------------------------------------------------
// Состояние
// ------------------------------------------------------------------------------------------------------------

async function openStatus(): Promise<void> {
  show('status');
  setText(statusError, null);
  await refreshStatus();
}

async function refreshStatus(): Promise<void> {
  try {
    const status = await api.status();
    renderStatus(status);
    renderActivity(status.activity);
    await refreshPushState();
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(statusError, `Состояние недоступно: ${describe(error)}`);
    }
  }
}

/** Ключ VAPID приходит в base64url; Push API ждёт байты. */
function decodeBase64Url(text: string): ArrayBuffer {
  const normalized = text.replace(/-/g, '+').replace(/_/g, '/');
  const padded = normalized.padEnd(Math.ceil(normalized.length / 4) * 4, '=');
  const binary = window.atob(padded);
  const buffer = new ArrayBuffer(binary.length);
  const bytes = new Uint8Array(buffer);
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }
  return buffer;
}

async function refreshPushState(): Promise<void> {
  setText(pushError, null);
  if (!('serviceWorker' in navigator) || !('PushManager' in window)) {
    setText(pushStateText, 'Уведомления не поддерживаются этим браузером.');
    pushEnable.hidden = true;
    pushDisable.hidden = true;
    pushDisableAll.hidden = true;
    return;
  }
  try {
    const state = await api.pushState();
    if (!state.enabled) {
      setText(pushStateText, 'Уведомления на сервере выключены.');
      pushEnable.hidden = true;
      pushDisable.hidden = true;
      pushDisableAll.hidden = true;
      return;
    }
    const registration = await navigator.serviceWorker.ready;
    const subscription = await registration.pushManager.getSubscription();
    const permission = Notification.permission;
    setText(
      pushStateText,
      subscription === null
        ? permission === 'denied'
          ? 'Уведомления запрещены в настройках браузера.'
          : 'Уведомления на этом устройстве выключены.'
        : 'Уведомления на этом устройстве включены.',
    );
    pushEnable.hidden = subscription !== null || permission === 'denied';
    pushDisable.hidden = subscription === null;
    pushDisableAll.hidden = subscription === null;
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(pushStateText, 'Состояние уведомлений недоступно.');
    }
  }
}

async function enablePush(): Promise<void> {
  setText(pushError, null);
  try {
    const state = await api.pushState();
    if (!state.enabled || state.public_key === null) {
      setText(pushError, 'Уведомления на сервере выключены.');
      return;
    }
    const permission = await Notification.requestPermission();
    if (permission !== 'granted') {
      setText(pushError, 'Браузер не разрешил уведомления.');
      await refreshPushState();
      return;
    }
    const registration = await navigator.serviceWorker.ready;
    const subscription = await registration.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: decodeBase64Url(state.public_key),
    });
    const json = subscription.toJSON();
    if (json.endpoint === undefined || json.keys?.p256dh === undefined || json.keys.auth === undefined) {
      setText(pushError, 'Подписка браузера неполная.');
      return;
    }
    await api.subscribePush({
      endpoint: json.endpoint,
      keys: { p256dh: json.keys.p256dh, auth: json.keys.auth },
    });
    toast('Уведомления включены');
    await refreshPushState();
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(pushError, `Не удалось включить уведомления: ${describe(error)}`);
    }
  }
}

async function disablePush(): Promise<void> {
  setText(pushError, null);
  try {
    const registration = await navigator.serviceWorker.ready;
    const subscription = await registration.pushManager.getSubscription();
    if (subscription !== null) {
      await api.unsubscribePush(subscription.endpoint).catch(() => undefined);
      await subscription.unsubscribe();
    }
    toast('Уведомления отключены на этом устройстве');
    await refreshPushState();
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(pushError, `Не удалось отключить: ${describe(error)}`);
    }
  }
}

async function disableAllPush(): Promise<void> {
  if (!window.confirm('Отключить уведомления на всех устройствах?')) {
    return;
  }
  setText(pushError, null);
  try {
    await api.unsubscribeAll();
    const registration = await navigator.serviceWorker.ready;
    const subscription = await registration.pushManager.getSubscription();
    if (subscription !== null) {
      await subscription.unsubscribe();
    }
    toast('Уведомления отключены на всех устройствах');
    await refreshPushState();
  } catch (error) {
    if (!handleAuthError(error)) {
      setText(pushError, `Не удалось отключить: ${describe(error)}`);
    }
  }
}

function usageTable(table: HTMLTableElement, rows: UsageRow[]): void {
  table.replaceChildren();
  const head = el('tr');
  for (const title of ['День', 'Модель', 'Обращений', 'Ошибок', 'Стоимость']) {
    head.append(el('th', undefined, title));
  }
  table.append(head);
  if (rows.length === 0) {
    const row = el('tr');
    const cell = el('td', 'muted', 'Нет данных');
    cell.colSpan = 5;
    row.append(cell);
    table.append(row);
    return;
  }
  for (const item of rows) {
    const row = el('tr');
    const cost = (item.cost_micro / 1_000_000).toFixed(4);
    for (const value of [
      item.day,
      item.model,
      String(item.requests),
      String(item.failed),
      `${cost} ${item.currency}`,
    ]) {
      row.append(el('td', undefined, value));
    }
    table.append(row);
  }
}

function stateText(state: string): string {
  switch (state) {
    case 'HEALTHY':
      return 'исправна';
    case 'DEGRADED':
      return 'сбоит';
    case 'UNAVAILABLE':
      return 'недоступна';
    default:
      return 'состояние неизвестно';
  }
}

function renderStatus(status: Status): void {
  statusAurora.textContent =
    status.aurora === 'running' ? 'Аврора работает' : `Состояние: ${status.aurora}`;
  statusModels.replaceChildren();
  for (const model of status.models) {
    const detail = model.last_error === null ? '' : ` · последняя ошибка: ${model.last_error}`;
    statusModels.append(
      el('li', undefined, `${model.order}. ${model.id} — ${stateText(model.state)}${detail}`),
    );
  }
  if (status.models.length === 0) {
    statusModels.append(el('li', 'muted', 'Модели не заданы'));
  }
  usageTable(usageToday, status.usage.today);
  usageTable(usageMonth, status.usage.last_30_days);
}

// ------------------------------------------------------------------------------------------------------------
// Выход
// ------------------------------------------------------------------------------------------------------------

async function logout(): Promise<void> {
  try {
    await api.logout();
  } catch {
    // Сессия могла уже истечь — всё равно возвращаемся к входу.
  }
  currentConversationId = null;
  messagesBox.replaceChildren();
  composer.hidden = true;
  requireLogin(null);
}

async function logoutAll(): Promise<void> {
  if (!window.confirm('Завершить все сессии на всех устройствах?')) {
    return;
  }
  try {
    await api.logoutAll();
    toast('Все сессии завершены');
  } catch (error) {
    if (!handleAuthError(error)) {
      toast(`Не удалось завершить сессии: ${describe(error)}`);
    }
    return;
  }
  currentConversationId = null;
  messagesBox.replaceChildren();
  composer.hidden = true;
  requireLogin(null);
}

// ------------------------------------------------------------------------------------------------------------
// Установка как приложение (PWA)
// ------------------------------------------------------------------------------------------------------------

function setupInstall(): void {
  window.addEventListener('beforeinstallprompt', (event) => {
    event.preventDefault();
    deferredInstall = event as Event & { prompt?: () => Promise<void> };
    setText($('install-text'), 'Установить Аврору как приложение?');
    installBanner.hidden = false;
  });
  installButton.addEventListener('click', () => {
    const prompt = deferredInstall?.prompt;
    if (prompt !== undefined) {
      void prompt.call(deferredInstall);
    }
    installBanner.hidden = true;
  });
  $('install-dismiss').addEventListener('click', () => {
    installBanner.hidden = true;
  });
  window.addEventListener('appinstalled', () => {
    installBanner.hidden = true;
    toast('Аврора установлена');
  });

  // iPhone и iPad: установка — через «Поделиться» → «На экран Домой»; подсказываем, если приложение не открыто
  // в отдельном окне.
  const isIos = /iphone|ipad|ipod/i.test(navigator.userAgent);
  const standalone =
    window.matchMedia('(display-mode: standalone)').matches ||
    (navigator as Navigator & { standalone?: boolean }).standalone === true;
  if (isIos && !standalone) {
    setText($('install-text'), 'Добавить на экран «Домой»: «Поделиться» → «На экран Домой».');
    installButton.hidden = true;
    installBanner.hidden = false;
  }
}

function registerServiceWorker(): void {
  if (!('serviceWorker' in navigator)) {
    return;
  }
  void navigator.serviceWorker
    .register('/sw.js')
    .then((registration) => {
      registration.addEventListener('updatefound', () => {
        const installing = registration.installing;
        if (installing === null) {
          return;
        }
        installing.addEventListener('statechange', () => {
          if (installing.state === 'installed' && navigator.serviceWorker.controller !== null) {
            updateBanner.hidden = false;
          }
        });
      });
    })
    .catch(() => {
      // Без service worker страница работает, но без установки и офлайн-оболочки.
    });
  $('reload').addEventListener('click', () => {
    const waiting = navigator.serviceWorker.controller;
    void navigator.serviceWorker.getRegistration().then((registration) => {
      registration?.waiting?.postMessage({ type: 'SKIP_WAITING' });
      void waiting;
      window.location.reload();
    });
  });
}

// ------------------------------------------------------------------------------------------------------------
// Запуск
// ------------------------------------------------------------------------------------------------------------

loginForm.addEventListener('submit', (event) => {
  void submitLogin(event);
});
composer.addEventListener('submit', (event) => {
  void submitMessage(event);
});
messageText.addEventListener('input', () => {
  messageText.style.height = 'auto';
  messageText.style.height = `${Math.min(messageText.scrollHeight, window.innerHeight * 0.4)}px`;
});
messageText.addEventListener('keydown', (event) => {
  if (event.key === 'Enter' && !event.shiftKey) {
    event.preventDefault();
    composer.requestSubmit();
  }
});
$('new-conversation').addEventListener('click', () => {
  void newConversation();
});
$('open-status').addEventListener('click', () => {
  void openStatus();
});
$('status-back').addEventListener('click', () => {
  show('chat');
});
$('status-refresh').addEventListener('click', () => {
  void refreshStatus();
});
$('logout').addEventListener('click', () => {
  void logout();
});
$('logout-all').addEventListener('click', () => {
  void logoutAll();
});
pushEnable.addEventListener('click', () => {
  void enablePush();
});
pushDisable.addEventListener('click', () => {
  void disablePush();
});
pushDisableAll.addEventListener('click', () => {
  void disableAllPush();
});
$('menu-toggle').addEventListener('click', () => {
  if (window.matchMedia('(max-width: 760px)').matches) {
    sidebar.classList.toggle('open');
  } else {
    sidebar.hidden = !sidebar.hidden;
  }
});

async function boot(): Promise<void> {
  registerServiceWorker();
  setupInstall();
  try {
    const session = await api.session();
    authMode = session.mode;
    if (authMode === 'none') {
      // Локальная разработка: входа нет, кнопки выхода не нужны (ADR-0027).
      $('logout').hidden = true;
      $('logout-all').hidden = true;
    }
    await openChat();
  } catch (error) {
    if (error instanceof ApiError && error.isUnauthorized) {
      show('login');
      passwordInput.focus();
      return;
    }
    show('login');
    setText(loginError, describe(error));
  }
}

void boot();
