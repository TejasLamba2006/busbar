import { request } from '../runtime'
import type { ActivityEvent, KeyChoice, ProxyEntry, RequestDetail, RequestLogPage, RequestLogSettings, TimelineRow } from '../../components/logs/types'

const clear: RequestInit = { method: 'DELETE' }

const logsEndpoints = {
  requestLog: (query: URLSearchParams, signal?: AbortSignal) =>
    request<RequestLogPage>(`/api/usage/request-log?${query}`, { signal }),
  requestLogDetail: (id: string, signal?: AbortSignal) =>
    request<{ detail: RequestDetail }>(`/api/usage/request-log/${encodeURIComponent(id)}`, { signal }),
  setRequestLog: (settings: Partial<RequestLogSettings>) =>
    request<RequestLogSettings>('/api/usage/request-log', { method: 'POST', body: JSON.stringify(settings) }),
  clearRequestLog: () => request('/api/usage/request-log', clear),
  timeline: (query: URLSearchParams, signal?: AbortSignal) =>
    request<{ rows: TimelineRow[]; running: TimelineRow[]; apiKeys: KeyChoice[]; now: number }>(`/api/usage/request-timeline?${query}`, { signal }),
  activity: (query: URLSearchParams, signal?: AbortSignal) =>
    request<{ events: ActivityEvent[]; hasMore: boolean }>(`/api/usage/activity?${query}`, { signal }),
  clearActivity: () => request('/api/usage/activity', clear),
  proxyLogs: (sinceId: number, signal?: AbortSignal) =>
    request<{ logs: ProxyEntry[]; total: number }>(`/api/usage/proxy-logs?limit=1000&sinceId=${sinceId}`, { signal }),
  clearProxyLogs: () => request('/api/usage/proxy-logs', clear),
}

export default logsEndpoints
