// Automation, attributes, organization and system pages as groups of the sidebar. The pages themselves (components,
// loaded on demand) are in automation/AutomationHost.svelte and manage/ManageHost.svelte; who sees what: manage/sections.ts.
import { msg } from '../../lib/i18n'
import { SECTION_ICON as I, type Area, type SectionDef } from '../manage/sections'
import { SYMBOL } from './icons'

export const SECTION_DEFS: SectionDef[] = [
  { path: 'automation/workflows', also: ['automation'], label: msg('common.workflows'), icon: I.workflows, area: 'automation', perm: 'workflow' },
  { path: 'automation/mail', label: msg('m.auto.mail_title'), icon: I.mail, area: 'automation', perm: 'mailrule', alsoPerm: 'workflow' },
  { path: 'automation/review', label: msg('m.ai.review_title'), icon: SYMBOL.ai, area: 'automation', perm: 'document', aiOnly: true },

  { path: 'attributes/tags', also: ['attributes'], label: msg('common.tags'), icon: I.tags, area: 'attributes', perm: 'tag' },
  { path: 'attributes/correspondents', label: msg('common.correspondents'), icon: I.correspondents, area: 'attributes', perm: 'correspondent' },
  { path: 'attributes/documenttypes', label: msg('common.document_types'), icon: I.documentTypes, area: 'attributes', perm: 'documenttype' },
  { path: 'attributes/storagepaths', label: msg('common.storage_paths'), icon: I.storagePaths, area: 'attributes', perm: 'storagepath' },
  { path: 'attributes/customfields', label: msg('m.workspace.fields'), icon: I.customFields, area: 'attributes', perm: 'customfield' },

  { path: 'savedviews', label: msg('common.saved_views'), icon: I.savedViews, area: 'order', perm: 'savedview' },
  { path: 'share-links', label: msg('common.share_links'), icon: I.shareLinks, area: 'order', perm: 'sharelink' },
  { path: 'tools/asn', label: msg('common.asn_labels'), icon: I.asn, area: 'order', perm: 'document' },
  { path: 'tools/scan', label: msg('scan.title'), icon: I.scan, area: 'order', perm: 'document', permAction: 'add' },
  { path: 'trash', label: msg('common.trash'), icon: I.trash, area: 'order', perm: 'document', permAction: 'delete' },

  { path: 'usersgroups', label: msg('common.users_groups'), icon: I.usersGroups, area: 'system', perm: 'user', adminOnly: true },
  // Entry only in "custom" mode; the route stays reachable for administrators in both modes (the classic/custom
  // switch is located there, link from the user management).
  { path: 'roles', label: msg('m.manage.roles'), icon: I.roles, area: 'system', perm: 'user', adminOnly: true, customRolesOnly: true },
  { path: 'mail', label: msg('common.mail'), icon: I.mail, area: 'system', perm: 'mailaccount' },
  { path: 'tools/scanners', label: msg('scanners.title'), icon: I.scanners, area: 'system', perm: null, superuserOnly: true },
  { path: 'protection', label: msg('protection.title'), icon: I.protection, area: 'system', perm: null, superuserOnly: true },
  { path: 'tasks', label: msg('m.manage.file_tasks'), icon: I.tasks, area: 'system', perm: 'paperlesstask' },
  { path: 'logs', label: msg('common.logs'), icon: I.logs, area: 'system', perm: null, adminOnly: true },
  { path: 'ai', label: msg('m.ai_settings.tab'), icon: SYMBOL.ai, area: 'system', perm: null, superuserOnly: true },
  // Configuration = Application (classic config) + Server (formerly Settings → System, route settings/system[/group])
  { path: 'config', also: ['settings/system'], label: msg('common.configuration'), icon: I.config, area: 'system', perm: 'applicationconfiguration', adminOnly: true },
]

/** `id` is part of the element ids (tour) and of the storage key */
export const NAV_GROUPS: { area: Area; id: string; label: string; icon: string }[] = [
  { area: 'automation', id: 'automation', label: msg('m.auto.title'), icon: SYMBOL.workflow },
  { area: 'attributes', id: 'attributes', label: msg('common.attributes'), icon: 'layers' },
  { area: 'order', id: 'organize', label: msg('m.manage.organize'), icon: SYMBOL.management },
  { area: 'system', id: 'system', label: msg('common.system'), icon: SYMBOL.configuration },
]
