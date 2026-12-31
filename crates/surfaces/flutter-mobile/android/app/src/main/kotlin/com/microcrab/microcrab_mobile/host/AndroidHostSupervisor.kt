package com.microcrab.microcrab_mobile.host

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Build
import android.os.IBinder
import android.os.Parcel
import android.os.Process
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.charset.StandardCharsets
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * Supervises isolated `IsolatedL2Service` worker instances and implements the
 * `conversation_host` v2 frame protocol over app-private workspaces.
 *
 * One isolated service instance is bound per execution using
 * `Context.bindIsolatedService` (API 29+). On cancel, detach, timeout, or
 * worker death, the service is unbound and any in-flight durable mutation is
 * left as `intent` / settled to `failed_unknown` without replay.
 */
class AndroidHostSupervisor(
    private val context: Context,
    private val filesDir: File = context.filesDir,
    var networkBrokerFactory: () -> NetworkBrokerImpl = { NetworkBrokerImpl() },
) {
    private val workspaces = ConcurrentHashMap<String, WorkspaceState>()
    private val bindExecutor = Executors.newCachedThreadPool { r ->
        Thread(r, "microcrab-l2-bind").apply { isDaemon = true }
    }
    private val execExecutor = Executors.newCachedThreadPool { r ->
        Thread(r, "microcrab-l2-exec").apply { isDaemon = true }
    }
    private val nextExecId = AtomicLong(1L)
    private val nextHandle = AtomicInteger(1)

    private fun workspaceKey(profileId: String, ownerId: String, workspaceId: String): String =
        "$profileId\u0000$ownerId\u0000$workspaceId"

    fun prepareWorkspace(profileId: String, ownerId: String, workspaceId: String): WorkspaceState {
        val key = workspaceKey(profileId, ownerId, workspaceId)
        return workspaces.computeIfAbsent(key) {
            WorkspaceState(
                broker = WorkspaceBrokerImpl(
                    filesDir = filesDir,
                    profileId = profileId,
                    ownerId = ownerId,
                    workspaceId = workspaceId,
                ),
            )
        }
    }

    fun closeWorkspace(profileId: String, ownerId: String, workspaceId: String) {
        val key = workspaceKey(profileId, ownerId, workspaceId)
        val state = workspaces.remove(key) ?: return
        state.closed.set(true)
        state.revokeAll()
    }

    /**
     * Bind a fresh isolated worker service instance using a unique `instanceName`.
     */
    private fun bindFreshIsolatedService(instanceName: String, timeoutMs: Long = 10_000L): IsolatedBinding {
        val intent = Intent(context, IsolatedL2Service::class.java)
        val latch = CountDownLatch(1)
        var remoteBinder: IBinder? = null
        val disconnected = AtomicBoolean(false)

        val conn = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
                remoteBinder = service
                latch.countDown()
            }

            override fun onServiceDisconnected(name: ComponentName?) {
                disconnected.set(true)
                remoteBinder = null
                latch.countDown()
            }

            override fun onBindingDied(name: ComponentName?) {
                disconnected.set(true)
                remoteBinder = null
                latch.countDown()
            }

            override fun onNullBinding(name: ComponentName?) {
                disconnected.set(true)
                latch.countDown()
            }
        }

        val bound = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            context.bindIsolatedService(
                intent,
                Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT,
                instanceName,
                bindExecutor,
                conn,
            )
        } else {
            false
        }
        if (!bound) {
            throw BrokerFault("unavailable", "bindIsolatedService refused isolated worker instance")
        }
        if (!latch.await(timeoutMs, TimeUnit.MILLISECONDS) || remoteBinder == null) {
            try {
                context.unbindService(conn)
            } catch (_: Throwable) {
            }
            throw BrokerFault("unavailable", "isolated worker service failed to connect")
        }
        return IsolatedBinding(context, conn, remoteBinder!!, disconnected)
    }

    /**
     * Probe actual OS isolation guarantees inside a fresh `IsolatedL2Service` process.
     */
    fun probeIsolation(sentinelPath: String = ""): Map<String, Any?> {
        val instanceName = "probe_${UUID.randomUUID().toString().replace("-", "").take(16)}"
        val binding = bindFreshIsolatedService(instanceName)
        return try {
            val data = Parcel.obtain()
            val reply = Parcel.obtain()
            try {
                data.writeInterfaceToken(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                data.writeString(sentinelPath)
                val ok = binding.binder.transact(
                    AndroidHostContracts.TX_SERVICE_PROBE_ISOLATION,
                    data,
                    reply,
                    0,
                )
                if (!ok) throw BrokerFault("unavailable", "probeIsolation binder transaction refused")
                reply.readException()
                val json = JSONObject(reply.readString() ?: "{}")
                val appUid = Process.myUid()
                val isolatedUid = json.optInt("isolatedUid", appUid)
                linkedMapOf(
                    "isolated" to json.optBoolean("isolated", false),
                    "isolatedUid" to isolatedUid,
                    "appUid" to appUid,
                    "directFileDenied" to json.optBoolean("directFileDenied", false),
                    "directSocketDenied" to json.optBoolean("directSocketDenied", false),
                    "directDnsDenied" to json.optBoolean("directDnsDenied", false),
                    "builtinCount" to json.optInt("builtinCount", 0),
                    "nativeError" to json.opt("nativeError")?.takeIf { it != JSONObject.NULL },
                    "directFileError" to json.opt("directFileError")?.takeIf { it != JSONObject.NULL },
                    "directSocketError" to json.opt("directSocketError")?.takeIf { it != JSONObject.NULL },
                )
            } finally {
                reply.recycle()
                data.recycle()
            }
        } finally {
            binding.close()
        }
    }

    fun cancelExecution(
        profileId: String,
        ownerId: String,
        workspaceId: String,
        handle: Int?,
        operationId: String?,
    ): Boolean {
        val state = workspaces[workspaceKey(profileId, ownerId, workspaceId)] ?: return false
        var anyCancelled = false
        if (handle != null) {
            state.processes[handle]?.let { entry ->
                entry.cancelAndUnbind()
                anyCancelled = true
            }
        }
        if (operationId != null) {
            state.activeRequestCancels.values.forEach { flag ->
                flag.set(true)
            }
            state.processes.values
                .filter { it.operationId == operationId }
                .forEach {
                    it.cancelAndUnbind()
                    anyCancelled = true
                }
        }
        if (handle == null && operationId == null) {
            state.processes.values.forEach {
                if (it.state == "running") {
                    it.cancelAndUnbind()
                    anyCancelled = true
                }
            }
        }
        return anyCancelled
    }

    /**
     * Handle one plain `conversation_host` v2 frame and return outgoing plain
     * frames (`pong`, `response`, `receipt`, `transfer_chunk`).
     */
    fun handleHostFrame(
        profileId: String,
        ownerId: String,
        workspaceId: String,
        leaseGeneration: String,
        scopeJson: JSONObject,
        frameJson: JSONObject,
    ): List<JSONObject> {
        val state = prepareWorkspace(profileId, ownerId, workspaceId)
        if (state.closed.get()) {
            return listOf(
                AndroidHostContracts.responseFrame(
                    frameJson.optString("request_id", ""),
                    frameJson.optString("operation_id", ""),
                    AndroidHostContracts.resultErr("denied", "Android Host workspace is closed"),
                ),
            )
        }
        if (!AndroidHostContracts.isValidConversationScope(scopeJson)) {
            return listOf(
                AndroidHostContracts.responseFrame(
                    frameJson.optString("request_id", ""),
                    frameJson.optString("operation_id", ""),
                    AndroidHostContracts.resultErr("binding_mismatch", "invalid conversation scope v3"),
                ),
            )
        }
        val frameLease = frameJson.optString("lease_generation", "")
        if (frameLease.isNotEmpty() && frameLease != leaseGeneration) {
            return listOf(
                AndroidHostContracts.responseFrame(
                    frameJson.optString("request_id", ""),
                    frameJson.optString("operation_id", ""),
                    AndroidHostContracts.resultErr("lease_expired", "Host frame lease mismatch"),
                ),
            )
        }

        val kind = frameJson.optString("kind", "")
        val requestId = frameJson.optString("request_id", "")

        return when (kind) {
            "ping" -> listOf(
                JSONObject()
                    .put("kind", "pong")
                    .put("lease_generation", leaseGeneration),
            )
            "cancel" -> {
                state.activeRequestCancels[requestId]?.set(true)
                state.requestProcesses[requestId]?.cancelAndUnbind()
                emptyList()
            }
            "status" -> {
                val operationId = frameJson.optString("operation_id", "")
                val receipt = state.broker.getReceipt(operationId)
                val scoped = if (receipt != null &&
                    AndroidHostContracts.sameConversationScope(receipt.optJSONObject("scope"), scopeJson)
                ) {
                    receipt
                } else {
                    null
                }
                listOf(AndroidHostContracts.receiptFrame(requestId, scoped))
            }
            "request" -> handleRequestFrame(state, scopeJson, frameJson)
            else -> listOf(
                AndroidHostContracts.responseFrame(
                    requestId,
                    frameJson.optString("operation_id", ""),
                    AndroidHostContracts.resultErr("unsupported", "unsupported Host frame kind: $kind"),
                ),
            )
        }
    }

    private fun handleRequestFrame(
        state: WorkspaceState,
        scopeJson: JSONObject,
        frameJson: JSONObject,
    ): List<JSONObject> {
        val requestId = frameJson.optString("request_id", "")
        val operationId = frameJson.optString("operation_id", "")
        val remainingBudgetMs = frameJson.optLong("remaining_budget_ms", 30_000L).coerceAtLeast(100L)
        val methodObj = frameJson.optJSONObject("method")
            ?: return listOf(
                AndroidHostContracts.responseFrame(
                    requestId,
                    operationId,
                    AndroidHostContracts.resultErr("invalid_request", "missing method object"),
                ),
            )
        val method = methodObj.optString("method", "")
        val params = methodObj.optJSONObject("params") ?: JSONObject()
        val cancelFlag = AtomicBoolean(false)
        state.activeRequestCancels[requestId] = cancelFlag

        val payloadDigest = AndroidHostContracts.sha256Hex(methodObj.toString())
        val isMutation = method in MUTATION_METHODS

        return try {
            if (isMutation && operationId.isNotBlank()) {
                val existing = state.broker.getReceipt(operationId)
                if (existing != null) {
                    if (!AndroidHostContracts.sameConversationScope(existing.optJSONObject("scope"), scopeJson) ||
                        existing.optString("payload_digest") != payloadDigest
                    ) {
                        return listOf(
                            AndroidHostContracts.responseFrame(
                                requestId,
                                operationId,
                                AndroidHostContracts.resultErr("operation_conflict", "Original operation payload or scope changed"),
                            ),
                        )
                    }
                    val existingState = existing.optJSONObject("state")
                    return when (existingState?.optString("state")) {
                        "completed" -> listOf(
                            AndroidHostContracts.responseFrame(
                                requestId,
                                operationId,
                                existingState.optJSONObject("result") ?: AndroidHostContracts.resultOk(JSONObject.NULL),
                            ),
                        )
                        else -> listOf(
                            AndroidHostContracts.responseFrame(
                                requestId,
                                operationId,
                                AndroidHostContracts.resultErr("outcome_unknown", "Original operation outcome is unresolved; refusing replay"),
                            ),
                        )
                    }
                }
                state.broker.recordIntent(operationId, payloadDigest, scopeJson)
                state.activeOperations.add(operationId)
            }

            val value = executeMethod(
                state = state,
                scopeJson = scopeJson,
                requestId = requestId,
                operationId = operationId,
                method = method,
                params = params,
                remainingBudgetMs = remainingBudgetMs,
                cancelFlag = cancelFlag,
            )
            val resultObj = AndroidHostContracts.resultOk(value)
            if (isMutation && operationId.isNotBlank()) {
                state.broker.recordCompleted(operationId, payloadDigest, scopeJson, resultObj)
                state.activeOperations.remove(operationId)
            }
            encodeResponseWithChunking(requestId, operationId, resultObj)
        } catch (fault: BrokerFault) {
            val code = mapBrokerCodeToWire(fault.code)
            val resultObj = AndroidHostContracts.resultErr(code, fault.message ?: code)
            if (isMutation && operationId.isNotBlank()) {
                if (code == "outcome_unknown") {
                    // Leave durable intent/failed_unknown without replay.
                    state.broker.recordFailedUnknown(operationId, payloadDigest, scopeJson, fault.message ?: code)
                } else {
                    state.broker.recordCompleted(operationId, payloadDigest, scopeJson, resultObj)
                }
                state.activeOperations.remove(operationId)
            }
            listOf(AndroidHostContracts.responseFrame(requestId, operationId, resultObj))
        } catch (t: Throwable) {
            val msg = t.message ?: t.javaClass.simpleName
            val resultObj = AndroidHostContracts.resultErr("io", msg)
            if (isMutation && operationId.isNotBlank()) {
                state.broker.recordFailedUnknown(operationId, payloadDigest, scopeJson, msg)
                state.activeOperations.remove(operationId)
            }
            listOf(AndroidHostContracts.responseFrame(requestId, operationId, resultObj))
        } finally {
            state.activeRequestCancels.remove(requestId)
            state.requestProcesses.remove(requestId)
        }
    }

    private fun executeMethod(
        state: WorkspaceState,
        scopeJson: JSONObject,
        requestId: String,
        operationId: String,
        method: String,
        params: JSONObject,
        remainingBudgetMs: Long,
        cancelFlag: AtomicBoolean,
    ): Any? {
        if (cancelFlag.get()) throw BrokerFault("cancelled", "request cancelled")
        val broker = state.broker
        return when (method) {
            "normalize" -> broker.relativeDisplayPath(params.optString("path", "/"))
            "cache_point" -> {
                val maxBytes = params.optLong("max_bytes", 0L)
                if (maxBytes < 1L || maxBytes > 8_388_608L) {
                    throw BrokerFault("invalid_request", "Invalid cache point byte limit")
                }
                val rel = broker.relativeDisplayPath(params.optString("path", ""))
                if (rel == ".") throw BrokerFault("unsupported", "Workspace root is not a file cache point")
                val vPath = broker.normalizeHostWorkspacePath(params.optString("path", ""))
                if (!broker.exists(vPath)) {
                    JSONObject().put("path", rel).put("data", JSONObject.NULL).put("version", JSONObject.NULL)
                } else {
                    val st = broker.stat(vPath)
                    if (st.optString("kind") == "directory") {
                        throw BrokerFault("unsupported", "Directory cache points are unavailable")
                    }
                    val bytes = broker.readFileBounded(vPath, maxBytes)
                    val arr = JSONArray()
                    for (b in bytes) arr.put(b.toInt() and 0xFF)
                    JSONObject()
                        .put("path", rel)
                        .put("data", arr)
                        .put("version", AndroidHostContracts.sha256Hex(bytes))
                }
            }
            "stat" -> {
                val vPath = broker.normalizeHostWorkspacePath(params.optString("path", "/"))
                if (vPath == "/") {
                    JSONObject().put("kind", "directory").put("size", "0").put("modified_ms", JSONObject.NULL)
                } else {
                    val st = broker.stat(vPath)
                    JSONObject()
                        .put("kind", st.optString("kind"))
                        .put("size", st.optLong("size", 0L).toString())
                        .put("modified_ms", st.opt("modified_ms") ?: JSONObject.NULL)
                }
            }
            "read_file" -> {
                val vPath = broker.normalizeHostWorkspacePath(params.optString("path", ""))
                val maxBytes = params.optLong("max_bytes", broker.maxFileBytes)
                val bytes = broker.readFileBounded(vPath, maxBytes)
                val arr = JSONArray()
                for (b in bytes) arr.put(b.toInt() and 0xFF)
                arr
            }
            "read" -> {
                val vPath = broker.normalizeHostWorkspacePath(params.optString("path", ""))
                val offsetLine = params.optInt("offset_line", 1)
                val maxLines = params.optInt("max_lines", 200)
                val maxBytes = params.optInt("max_bytes", 262_144)
                if (offsetLine < 1 || maxLines < 1 || maxBytes < 1) {
                    throw BrokerFault("invalid_request", "Invalid text bounds")
                }
                val bytes = broker.readFileBounded(vPath)
                val text = String(bytes, StandardCharsets.UTF_8)
                val lines = Regex("[^\\n]*\\n|[^\\n]+$").findAll(text).map { it.value }.toList()
                val sb = StringBuilder()
                var at = offsetLine - 1
                var count = 0
                var usedBytes = 0
                while (at < lines.size && count < maxLines) {
                    val lineBytes = lines[at].toByteArray(StandardCharsets.UTF_8).size
                    if (usedBytes + lineBytes > maxBytes) break
                    sb.append(lines[at])
                    usedBytes += lineBytes
                    at++
                    count++
                }
                if (count == 0 && at < lines.size) {
                    throw BrokerFault("limit", "A file line exceeds the requested byte limit")
                }
                JSONObject()
                    .put("content", sb.toString())
                    .put("start_line", offsetLine)
                    .put("next_line", if (at < lines.size) at + 1 else JSONObject.NULL)
                    .put("truncated", at < lines.size)
                    .put("version", AndroidHostContracts.sha256Hex(bytes))
            }
            "write" -> {
                val vPath = broker.normalizeHostWorkspacePath(params.optString("path", ""))
                val content = params.optString("content", "").toByteArray(StandardCharsets.UTF_8)
                val pre = params.optJSONObject("precondition")
                val expectedSha = pre?.optString("sha256")?.takeIf { it.isNotBlank() }
                    ?: pre?.optString("version")?.takeIf { it.isNotBlank() }
                val mustNotExist = pre?.optString("kind") == "absent" || pre?.optBoolean("must_not_exist", false) == true
                val mustExist = pre?.optString("kind") == "present"
                val version = broker.writeFileAtomic(
                    path = vPath,
                    data = content,
                    expectedSha256 = expectedSha,
                    mustNotExist = mustNotExist,
                    mustExist = mustExist,
                )
                JSONObject()
                    .put("path", broker.relativeDisplayPath(vPath))
                    .put("bytes", content.size)
                    .put("version", version)
            }
            "preflight_mutations" -> {
                val requests = params.optJSONArray("requests")
                    ?: throw BrokerFault("invalid_request", "missing requests array")
                val normalized = JSONArray()
                for (i in 0 until requests.length()) {
                    val req = requests.optJSONObject(i) ?: throw BrokerFault("invalid_request", "invalid mutation entry")
                    val target = broker.normalizeHostWorkspacePath(req.optString("path", ""))
                    val copy = JSONObject(req.toString()).put("path", broker.relativeDisplayPath(target))
                    normalized.put(copy)
                }
                normalized
            }
            "mutate" -> {
                val kind = params.optString("kind", params.optString("op", "write"))
                val vPath = broker.normalizeHostWorkspacePath(params.optString("path", ""))
                when (kind) {
                    "write", "create", "replace" -> {
                        val content = params.optString("content", "").toByteArray(StandardCharsets.UTF_8)
                        val version = broker.writeFileAtomic(vPath, content)
                        JSONObject().put("path", broker.relativeDisplayPath(vPath)).put("version", version)
                    }
                    "delete", "remove" -> {
                        broker.remove(vPath, params.optBoolean("recursive", false))
                        JSONObject().put("path", broker.relativeDisplayPath(vPath)).put("deleted", true)
                    }
                    "mkdir" -> {
                        broker.mkdir(vPath, params.optBoolean("recursive", true))
                        JSONObject().put("path", broker.relativeDisplayPath(vPath)).put("created", true)
                    }
                    "rename" -> {
                        val toPath = broker.normalizeHostWorkspacePath(params.optString("to", ""))
                        broker.rename(vPath, toPath)
                        JSONObject().put("from", broker.relativeDisplayPath(vPath)).put("to", broker.relativeDisplayPath(toPath))
                    }
                    else -> throw BrokerFault("unsupported", "unsupported mutation kind: $kind")
                }
            }
            "shell_launch" -> launchShell(state, requestId, operationId, params, remainingBudgetMs, cancelFlag)
            "process_inventory" -> {
                val arr = JSONArray()
                for (entry in state.processes.values) {
                    arr.put(
                        JSONObject()
                            .put("handle", entry.handle)
                            .put("pid", JSONObject.NULL)
                            .put("state", entry.stateObject())
                            .put("revision", entry.revision),
                    )
                }
                arr
            }
            "process_status" -> {
                val entry = requireProcess(state, params.optInt("handle", -1))
                JSONObject()
                    .put("pid", JSONObject.NULL)
                    .put("state", entry.stateObject().optString("state"))
                    .put("elapsed_s", (System.currentTimeMillis() - entry.startedAtMs) / 1000L)
                    .also { obj ->
                        entry.stateObject().optJSONObject("status")?.let { obj.put("status", it) }
                        if (entry.reason != null) obj.put("reason", entry.reason)
                    }
            }
            "process_wait" -> {
                val entry = requireProcess(state, params.optInt("handle", -1))
                val waitDeadline = System.currentTimeMillis() + remainingBudgetMs
                while (entry.state == "running") {
                    if (cancelFlag.get()) throw BrokerFault("cancelled", "process wait cancelled")
                    val left = waitDeadline - System.currentTimeMillis()
                    if (left <= 0L) throw BrokerFault("timeout", "process wait timed out")
                    entry.doneLatch.await(minOf(left, 200L), TimeUnit.MILLISECONDS)
                }
                if (entry.state == "failed") throw BrokerFault("outcome_unknown", entry.reason ?: "isolated process failed")
                JSONObject()
                    .put("code", entry.exitCode ?: JSONObject.NULL)
                    .put("signal", entry.signal ?: JSONObject.NULL)
            }
            "process_kill" -> {
                val entry = requireProcess(state, params.optInt("handle", -1))
                entry.cancelAndUnbind()
                JSONObject.NULL
            }
            "process_release" -> {
                val handle = params.optInt("handle", -1)
                val entry = requireProcess(state, handle)
                entry.cancelAndUnbind()
                state.processes.remove(handle)
                JSONObject.NULL
            }
            "shell_capture_status" -> {
                val entry = requireProcess(state, params.optInt("handle", -1))
                entry.captureStatus()
            }
            "shell_read" -> {
                val entry = requireProcess(state, params.optInt("handle", -1))
                val from = params.optJSONObject("from")
                entry.readCapture(from)
            }
            "shell_drain" -> {
                val entry = requireProcess(state, params.optInt("handle", -1))
                val maxBytes = params.optInt("max_bytes", 65_536).coerceAtLeast(1)
                entry.drainCapture(maxBytes)
            }
            "recovery" -> {
                val receipts = JSONArray()
                for (r in broker.listReceipts()) {
                    if (AndroidHostContracts.sameConversationScope(r.optJSONObject("scope"), scopeJson)) {
                        receipts.put(r)
                    }
                }
                // The server deserializes the recovery result as
                // Vec<OperationReceipt> (proxy reconciliation), the same bare
                // array the browser and native hosts return. An object such as
                // {receipts, active_operations} is rejected with
                // "invalid Host recovery receipts".
                receipts
            }
            "settle_unknown" -> {
                val opId = params.optString("operation_id", "")
                val digest = params.optString("payload_digest", "")
                val reqScope = params.optJSONObject("scope") ?: scopeJson
                broker.settleUnknown(opId, digest, reqScope, scopeJson, state.activeOperations)
            }
            else -> throw BrokerFault("unsupported", "unsupported Android Host method: $method")
        }
    }

    private fun launchShell(
        state: WorkspaceState,
        requestId: String,
        operationId: String,
        params: JSONObject,
        remainingBudgetMs: Long,
        cancelFlag: AtomicBoolean,
    ): JSONObject {
        val command = params.optString("command", "")
        if (command.isBlank() || command.toByteArray(StandardCharsets.UTF_8).size > 65_536) {
            throw BrokerFault("invalid_request", "Invalid shell command length")
        }
        val outputBytes = params.optInt("output_bytes", 262_144).coerceIn(1, 1_048_576)
        val cwdRaw = params.optString("cwd", "/")
        val cwd = state.broker.normalizeHostWorkspacePath(cwdRaw)
        val handle = nextHandle.getAndIncrement()
        val executionId = nextExecId.getAndIncrement()
        val instanceName = "exec_${executionId}_${UUID.randomUUID().toString().replace("-", "").take(12)}"
        val binding = bindFreshIsolatedService(instanceName)
        val revoked = AtomicBoolean(false)
        val execCancelled = AtomicBoolean(false)

        val entry = ProcessEntry(
            handle = handle,
            executionId = executionId,
            operationId = operationId,
            binding = binding,
            revoked = revoked,
            cancelled = execCancelled,
            outputLimit = outputBytes,
        )
        state.processes[handle] = entry
        state.requestProcesses[requestId] = entry

        val limitsJson = JSONObject()
            .put("max_read_bytes", state.broker.maxFileBytes)
            .put("max_write_bytes", state.broker.maxFileBytes)
            .put("max_output_bytes", outputBytes)
            .put("timeout_ms", remainingBudgetMs.coerceAtMost(60_000L))
            .toString()

        val wsBinder = state.broker.asBinder { revoked.get() || state.closed.get() }
        val netBinder = networkBrokerFactory().asBinder(revoked, execCancelled)

        execExecutor.execute {
            try {
                if (cancelFlag.get()) {
                    entry.cancelAndUnbind()
                    return@execute
                }
                val data = Parcel.obtain()
                val reply = Parcel.obtain()
                val outputJson = try {
                    data.writeInterfaceToken(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                    data.writeLong(executionId)
                    data.writeString(command)
                    data.writeString(cwd)
                    data.writeString(limitsJson)
                    data.writeStrongBinder(wsBinder)
                    data.writeStrongBinder(netBinder)
                    val ok = binding.binder.transact(
                        AndroidHostContracts.TX_SERVICE_EXECUTE,
                        data,
                        reply,
                        0,
                    )
                    if (!ok || binding.disconnected.get()) {
                        throw BrokerFault("outcome_unknown", "isolated worker died during execution")
                    }
                    reply.readException()
                    reply.readString() ?: throw BrokerFault("outcome_unknown", "isolated worker returned null")
                } finally {
                    reply.recycle()
                    data.recycle()
                }
                val parsed = JSONObject(outputJson)
                entry.appendOutput(
                    parsed.optString("stdout", ""),
                    parsed.optString("stderr", ""),
                )
                if (parsed.optBoolean("cancelled", false) || execCancelled.get()) {
                    entry.markKilled()
                } else {
                    entry.markExited(parsed.optInt("exit_code", 1))
                }
            } catch (t: Throwable) {
                if (execCancelled.get()) {
                    entry.markKilled()
                } else {
                    entry.markFailed(t.message ?: t.javaClass.simpleName)
                }
            } finally {
                revoked.set(true)
                binding.close()
            }
        }

        return JSONObject()
            .put("handle", handle)
            .put("pid", JSONObject.NULL)
            .put("revision", entry.revision)
    }

    private fun requireProcess(state: WorkspaceState, handle: Int): ProcessEntry {
        return state.processes[handle] ?: throw BrokerFault("not_found", "process handle not found: $handle")
    }

    /**
     * Split oversized responses into 16 KiB plain `transfer_chunk` frames
     * followed by the `response` frame carrying a `TransferRef`.
     */
    private fun encodeResponseWithChunking(
        requestId: String,
        operationId: String,
        resultObj: JSONObject,
    ): List<JSONObject> {
        val fullFrame = AndroidHostContracts.responseFrame(requestId, operationId, resultObj)
        val encodedBytes = fullFrame.toString().toByteArray(StandardCharsets.UTF_8)
        if (encodedBytes.size <= AndroidHostContracts.MAX_FRAME_BYTES - 2048) {
            return listOf(fullFrame)
        }
        val okPayload = resultObj.opt("Ok") ?: return listOf(fullFrame)
        val payloadBytes = okPayload.toString().toByteArray(StandardCharsets.UTF_8)
        val transferId = UUID.randomUUID().toString()
        val digest = AndroidHostContracts.sha256Hex(payloadBytes)
        val frames = ArrayList<JSONObject>()
        var offset = 0
        var seq = 0
        while (offset < payloadBytes.size) {
            val end = minOf(offset + AndroidHostContracts.MAX_CHUNK_BYTES, payloadBytes.size)
            val chunkArr = JSONArray()
            for (i in offset until end) {
                chunkArr.put(payloadBytes[i].toInt() and 0xFF)
            }
            frames.add(
                JSONObject()
                    .put("kind", "transfer_chunk")
                    .put("transfer_id", transferId)
                    .put("sequence", seq)
                    .put("data", chunkArr)
                    .put("eof", end >= payloadBytes.size),
            )
            offset = end
            seq++
        }
        val ref = JSONObject()
            .put("transfer_id", transferId)
            .put("byte_length", payloadBytes.size.toLong())
            .put("sha256", digest)
            .put("kind", "json")
        frames.add(
            AndroidHostContracts.responseFrame(
                requestId,
                operationId,
                AndroidHostContracts.resultOk(JSONObject().put("transfer", ref)),
            ),
        )
        return frames
    }

    private fun mapBrokerCodeToWire(code: String): String = when (code) {
        "permission_denied" -> "denied"
        "too_large" -> "limit"
        "invalid_path" -> "invalid_request"
        "unavailable" -> "outcome_unknown"
        "already_exists" -> "conflict"
        "not_found", "parent_not_found" -> "not_found"
        "unsupported", "denied", "timeout", "cancelled", "conflict",
        "operation_conflict", "invalid_request", "limit", "io",
        "disconnected", "lease_expired", "outcome_unknown", "binding_mismatch" -> code
        else -> "io"
    }

    companion object {
        private val MUTATION_METHODS = setOf(
            "write",
            "mutate",
            "shell_launch",
            "process_kill",
            "process_release",
            "shell_drain",
        )
    }

    class WorkspaceState(
        val broker: WorkspaceBrokerImpl,
    ) {
        val closed = AtomicBoolean(false)
        val processes = ConcurrentHashMap<Int, ProcessEntry>()
        val requestProcesses = ConcurrentHashMap<String, ProcessEntry>()
        val activeRequestCancels = ConcurrentHashMap<String, AtomicBoolean>()
        val activeOperations: MutableSet<String> = ConcurrentHashMap.newKeySet()

        fun revokeAll() {
            activeRequestCancels.values.forEach { it.set(true) }
            processes.values.forEach { it.cancelAndUnbind() }
            processes.clear()
            requestProcesses.clear()
        }
    }

    class IsolatedBinding(
        private val context: Context,
        private val connection: ServiceConnection,
        val binder: IBinder,
        val disconnected: AtomicBoolean,
    ) {
        private val closed = AtomicBoolean(false)

        fun close() {
            if (!closed.compareAndSet(false, true)) return
            disconnected.set(true)
            try {
                context.unbindService(connection)
            } catch (_: Throwable) {
            }
        }
    }

    class ProcessEntry(
        val handle: Int,
        val executionId: Long,
        val operationId: String,
        private val binding: IsolatedBinding,
        private val revoked: AtomicBoolean,
        private val cancelled: AtomicBoolean,
        private val outputLimit: Int,
    ) {
        val startedAtMs: Long = System.currentTimeMillis()
        val doneLatch = CountDownLatch(1)

        @Volatile
        var state: String = "running"

        @Volatile
        var exitCode: Int? = null

        @Volatile
        var signal: String? = null

        @Volatile
        var reason: String? = null

        @Volatile
        var revision: Long = 1L

        private val captureLock = Any()
        private var stdoutBuf = StringBuilder()
        private var stderrBuf = StringBuilder()
        private var stdoutOffset = 0
        private var stderrOffset = 0
        private var truncated = false

        fun appendOutput(out: String, err: String) = synchronized(captureLock) {
            if (out.length > outputLimit) {
                stdoutBuf.append(out.substring(0, outputLimit))
                truncated = true
            } else {
                stdoutBuf.append(out)
            }
            if (err.length > outputLimit) {
                stderrBuf.append(err.substring(0, outputLimit))
                truncated = true
            } else {
                stderrBuf.append(err)
            }
            revision++
        }

        fun markExited(code: Int) {
            synchronized(captureLock) {
                if (state != "running") return
                state = "exited"
                exitCode = code
                revision++
            }
            doneLatch.countDown()
        }

        fun markKilled() {
            synchronized(captureLock) {
                if (state != "running") return
                state = "exited"
                exitCode = null
                signal = "Kill"
                revision++
            }
            doneLatch.countDown()
        }

        fun markFailed(message: String) {
            synchronized(captureLock) {
                if (state != "running") return
                state = "failed"
                reason = message
                revision++
            }
            doneLatch.countDown()
        }

        fun cancelAndUnbind() {
            cancelled.set(true)
            revoked.set(true)
            try {
                if (!binding.disconnected.get()) {
                    val data = Parcel.obtain()
                    val reply = Parcel.obtain()
                    try {
                        data.writeInterfaceToken(AndroidHostContracts.ISOLATED_SERVICE_DESCRIPTOR)
                        data.writeLong(executionId)
                        binding.binder.transact(AndroidHostContracts.TX_SERVICE_CANCEL, data, reply, 0)
                    } finally {
                        reply.recycle()
                        data.recycle()
                    }
                }
            } catch (_: Throwable) {
            } finally {
                binding.close()
                markKilled()
            }
        }

        fun stateObject(): JSONObject = when (state) {
            "running" -> JSONObject().put("state", "running")
            "failed" -> JSONObject().put("state", "failed").put("reason", reason ?: "failed")
            else -> JSONObject()
                .put("state", "exited")
                .put(
                    "status",
                    JSONObject()
                        .put("code", exitCode ?: JSONObject.NULL)
                        .put("signal", signal ?: JSONObject.NULL),
                )
        }

        fun captureStatus(): JSONObject = synchronized(captureLock) {
            JSONObject()
                .put("closed", state != "running")
                .put(
                    "cursor",
                    JSONObject()
                        .put("stdout", stdoutOffset)
                        .put("stderr", stderrOffset),
                )
                .put("stdout_bytes", stdoutBuf.toString().toByteArray(StandardCharsets.UTF_8).size)
                .put("stderr_bytes", stderrBuf.toString().toByteArray(StandardCharsets.UTF_8).size)
                .put("truncated", truncated)
        }

        fun readCapture(from: JSONObject?): JSONObject = synchronized(captureLock) {
            val outFrom = (from?.optInt("stdout", stdoutOffset) ?: stdoutOffset).coerceAtLeast(0)
            val errFrom = (from?.optInt("stderr", stderrOffset) ?: stderrOffset).coerceAtLeast(0)
            val outBytes = stdoutBuf.toString().toByteArray(StandardCharsets.UTF_8)
            val errBytes = stderrBuf.toString().toByteArray(StandardCharsets.UTF_8)
            val outSlice = if (outFrom < outBytes.size) String(outBytes, outFrom, outBytes.size - outFrom, StandardCharsets.UTF_8) else ""
            val errSlice = if (errFrom < errBytes.size) String(errBytes, errFrom, errBytes.size - errFrom, StandardCharsets.UTF_8) else ""
            JSONObject()
                .put("stdout", outSlice)
                .put("stderr", errSlice)
                .put(
                    "cursor",
                    JSONObject()
                        .put("stdout", outBytes.size)
                        .put("stderr", errBytes.size),
                )
                .put("closed", state != "running")
                .put("truncated", truncated)
        }

        fun drainCapture(maxBytes: Int): JSONObject = synchronized(captureLock) {
            val outBytes = stdoutBuf.toString().toByteArray(StandardCharsets.UTF_8)
            val errBytes = stderrBuf.toString().toByteArray(StandardCharsets.UTF_8)
            val outTake = minOf(maxBytes, outBytes.size - stdoutOffset).coerceAtLeast(0)
            val errTake = minOf((maxBytes - outTake).coerceAtLeast(0), errBytes.size - stderrOffset).coerceAtLeast(0)
            val outSlice = String(outBytes, stdoutOffset, outTake, StandardCharsets.UTF_8)
            val errSlice = String(errBytes, stderrOffset, errTake, StandardCharsets.UTF_8)
            stdoutOffset += outTake
            stderrOffset += errTake
            JSONObject()
                .put("stdout", outSlice)
                .put("stderr", errSlice)
                .put(
                    "cursor",
                    JSONObject()
                        .put("stdout", stdoutOffset)
                        .put("stderr", stderrOffset),
                )
                .put("closed", state != "running")
                .put("truncated", truncated)
        }
    }
}

/**
 * Pure-Android entrypoint called by Flutter's `MainActivity` MethodChannel
 * (or directly by instrumented tests) with zero Flutter SDK dependency.
 */
class AndroidHostChannelHandler(
    private val context: Context,
    val supervisor: AndroidHostSupervisor = AndroidHostSupervisor(context),
) {
    fun handle(method: String, arguments: Any?, resultCallback: (Result<Any?>) -> Unit) {
        try {
            val args = arguments as? Map<*, *> ?: emptyMap<Any?, Any?>()
            when (method) {
                "prepareWorkspace" -> {
                    val profileId = args.requireString("profileId")
                    val ownerId = args.requireString("ownerId")
                    val workspaceId = args.requireString("workspaceId")
                    val ws = supervisor.prepareWorkspace(profileId, ownerId, workspaceId)
                    resultCallback(
                        Result.success(
                            linkedMapOf(
                                "workspaceRoot" to ws.broker.workspaceRoot.absolutePath,
                                "ready" to true,
                            ),
                        ),
                    )
                }
                "handleHostFrame" -> {
                    val profileId = args.requireString("profileId")
                    val ownerId = args.requireString("ownerId")
                    val workspaceId = args.requireString("workspaceId")
                    val leaseGeneration = args.requireString("leaseGeneration")
                    val scopeMap = args["scope"] as? Map<*, *>
                        ?: throw IllegalArgumentException("missing scope map")
                    val frameMap = args["frame"] as? Map<*, *>
                        ?: throw IllegalArgumentException("missing frame map")
                    val scopeJson = AndroidHostContracts.toJsonValue(scopeMap) as JSONObject
                    val frameJson = AndroidHostContracts.toJsonValue(frameMap) as JSONObject
                    val outFrames = supervisor.handleHostFrame(
                        profileId = profileId,
                        ownerId = ownerId,
                        workspaceId = workspaceId,
                        leaseGeneration = leaseGeneration,
                        scopeJson = scopeJson,
                        frameJson = frameJson,
                    )
                    val outList = outFrames.map { AndroidHostContracts.fromJsonValue(it) as Map<*, *> }
                    resultCallback(Result.success(outList))
                }
                "cancelExecution" -> {
                    val profileId = args.requireString("profileId")
                    val ownerId = args.requireString("ownerId")
                    val workspaceId = args.requireString("workspaceId")
                    val handle = (args["handle"] as? Number)?.toInt()
                    val operationId = args["operationId"] as? String
                    val cancelled = supervisor.cancelExecution(profileId, ownerId, workspaceId, handle, operationId)
                    resultCallback(Result.success(linkedMapOf("cancelled" to cancelled)))
                }
                "closeWorkspace" -> {
                    val profileId = args.requireString("profileId")
                    val ownerId = args.requireString("ownerId")
                    val workspaceId = args.requireString("workspaceId")
                    supervisor.closeWorkspace(profileId, ownerId, workspaceId)
                    resultCallback(Result.success(linkedMapOf("closed" to true)))
                }
                "probeIsolation" -> {
                    val sentinelPath = (args["sentinelPath"] as? String) ?: ""
                    resultCallback(Result.success(supervisor.probeIsolation(sentinelPath)))
                }
                else -> resultCallback(Result.failure(UnsupportedOperationException("unknown host method: $method")))
            }
        } catch (t: Throwable) {
            resultCallback(Result.failure(t))
        }
    }

    private fun Map<*, *>.requireString(key: String): String {
        val value = this[key] as? String
        if (value.isNullOrBlank()) {
            throw IllegalArgumentException("missing or blank string argument: $key")
        }
        return value
    }
}
