import type { ProviderNotification } from '../types'
import { request } from '../runtime'

const notificationsEndpoints = {
  getNotifications: () =>
    request<{ notifications: ProviderNotification[]; unread: number }>('/api/notifications'),
  markNotificationsRead: (payload: { ids: string[] } | { all: true }) =>
    request<{ unread: number }>('/api/notifications/read', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
}

export default notificationsEndpoints
