// Name, description and icon of the home page components (panel, bar on the component, Settings → Appearance).
import { msg } from '../../lib/i18n'
import type { WidgetId } from './widgets'

export const LABEL: Record<WidgetId, [string, string, string]> = {
  ask: [msg('m.home.ask_archive'), msg('m.home.ask_archive_hint'), 'stars'],
  deadlines: [msg('m.home.deadlines'), msg('m.home.deadlines_hint'), 'calendar-event'],
  inbox: [msg('common.inbox'), msg('m.home.inbox_hint'), 'inbox'],
  recent: [msg('m.home.recent'), msg('m.home.recent_hint'), 'clock-history'],
  views: [msg('common.saved_views'), msg('m.home.views_hint'), 'bookmark'],
  year: [msg('m.home.year_bar'), msg('m.home.year_bar_hint'), 'calendar3'],
  stats: [msg('dashboard.statistics'), msg('m.home.stats_hint'), 'grid-1x2'],
  filetypes: [msg('m.home.file_types'), msg('m.home.file_types_hint'), 'file-earmark'],
  upload: [msg('common.upload'), msg('m.home.upload_hint'), 'cloud-arrow-up'],
  ai: [msg('m.ai.review_title'), msg('m.ai.widget_hint'), 'stars'],
}
