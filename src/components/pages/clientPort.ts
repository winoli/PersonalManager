/**
 * `PagesPort` 的真实实现：每个方法直接调用 `src/api/client.ts` 的 IPC 函数，
 * 不缓存、不重试、不改写错误；错误原样（IpcErrorException）抛给页面展示。
 */
import {
  applyConfigImport,
  cancelQueuedRequest,
  deleteTaskSchedule,
  exportConfig,
  getActivityPage,
  getDashboard,
  getExecutionDetail,
  getServiceDetail,
  getTaskDetail,
  getTaskSchedule,
  precheckRegistration,
  previewConfigImport,
  previewTaskSchedule,
  registerPackage,
  restartService,
  runTask,
  saveTaskSchedule,
  setTaskScheduleEnabled,
  startService,
  stopExecution,
  stopService,
  stopTaskExecutions,
  updateServicePolicy,
  updateTaskPolicy,
} from '@/api/client'

import type { PagesPort } from './port'

export function createPagesClientPort(): PagesPort {
  return {
    getDashboard: () => getDashboard(),
    getActivityPage: (query = {}) => getActivityPage(query),
    getTaskDetail: (registrationId) => getTaskDetail(registrationId),
    getServiceDetail: (registrationId) => getServiceDetail(registrationId),
    getExecutionDetail: (executionId) => getExecutionDetail(executionId),
    precheckRegistration: (directory) => precheckRegistration(directory),
    registerPackage: (request) => registerPackage(request),
    runTask: (registrationId, inputs, idempotencyKey) =>
      runTask(registrationId, inputs ?? null, idempotencyKey ?? null),
    stopExecution: (executionId) => stopExecution(executionId),
    stopTaskExecutions: (registrationId) => stopTaskExecutions(registrationId),
    cancelQueuedRequest: (requestId) => cancelQueuedRequest(requestId),
    startService: (registrationId) => startService(registrationId),
    stopService: (registrationId) => stopService(registrationId),
    restartService: (registrationId) => restartService(registrationId),
    exportConfig: () => exportConfig(),
    previewConfigImport: (content) => previewConfigImport(content),
    applyConfigImport: (request) => applyConfigImport(request),
    previewTaskSchedule: (spec, count) => previewTaskSchedule(spec, count ?? null),
    getTaskSchedule: (registrationId) => getTaskSchedule(registrationId),
    saveTaskSchedule: (registrationId, spec, enabled) =>
      saveTaskSchedule(registrationId, spec, enabled ?? null),
    setTaskScheduleEnabled: (registrationId, enabled) =>
      setTaskScheduleEnabled(registrationId, enabled),
    deleteTaskSchedule: (registrationId) => deleteTaskSchedule(registrationId),
    updateTaskPolicy: (registrationId, policy) => updateTaskPolicy(registrationId, policy),
    updateServicePolicy: (registrationId, policy) => updateServicePolicy(registrationId, policy),
  }
}
