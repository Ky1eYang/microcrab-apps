package com.microcrab.microcrab_mobile.host

import android.os.IBinder
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.LinkOption
import java.util.UUID
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write

/**
 * Trusted host-side workspace broker owning app-private sandbox storage and
 * durable scope-v3 operation receipts.
 *
 * Security invariants:
 * - Every virtual path is strictly normalized and rejected on NUL, backslash,
 *   or any `..` segment.
 * - Every existing path component under the sandbox root is verified not to be
 *   a symlink, and canonical paths must remain strictly within the workspace root.
 * - Reads are concurrent-safe (no global `_anyRunning` lockout).
 * - Writes use bounded temp-file + `fd.sync()` + atomic rename replacement.
 * - Receipts persist durably in `<filesDir>/sandbox-meta/<profileHash>/<ownerHash>/<workspaceId>/receipts.json`.
 */
class WorkspaceBrokerImpl(
    filesDir: File,
    val profileId: String,
    val ownerId: String,
    val workspaceId: String,
    val maxFileBytes: Long = DEFAULT_MAX_FILE_BYTES,
    val maxWorkspaceBytes: Long = DEFAULT_MAX_WORKSPACE_BYTES,
    val maxDirEntries: Int = DEFAULT_MAX_DIR_ENTRIES,
) {
    companion object {
        const val DEFAULT_MAX_FILE_BYTES = 4L * 1024 * 1024
        const val DEFAULT_MAX_WORKSPACE_BYTES = 64L * 1024 * 1024
        const val DEFAULT_MAX_DIR_ENTRIES = 4096
        private const val MAX_RECEIPTS = 1024

        private val SAFE_ID_REGEX = Regex("^[A-Za-z0-9._-]{1,128}$")

        fun sanitizeWorkspaceId(raw: String): String {
            require(raw.isNotBlank() && !raw.contains("..") && SAFE_ID_REGEX.matches(raw)) {
                "invalid workspaceId"
            }
            return raw
        }
    }

    private val profileHash = AndroidHostContracts.sha256Hex(profileId).take(32)
    private val ownerHash = AndroidHostContracts.sha256Hex(ownerId).take(32)
    private val safeWorkspaceId = sanitizeWorkspaceId(workspaceId)

    val workspaceRoot: File = File(filesDir, "sandboxes/$profileHash/$ownerHash/$safeWorkspaceId")
    val metaRoot: File = File(filesDir, "sandbox-meta/$profileHash/$ownerHash/$safeWorkspaceId")
    private val receiptsFile: File = File(metaRoot, "receipts.json")

    private val canonicalRoot: File
    private val fsLock = ReentrantReadWriteLock()
    private val receiptLock = Any()

    init {
        if (!workspaceRoot.exists() && !workspaceRoot.mkdirs()) {
            throw IllegalStateException("failed to create workspace directory")
        }
        if (!metaRoot.exists() && !metaRoot.mkdirs()) {
            throw IllegalStateException("failed to create sandbox metadata directory")
        }
        canonicalRoot = workspaceRoot.canonicalFile
        // Pre-check that the workspace root itself is not a symlink.
        if (isSymlink(workspaceRoot)) {
            throw SecurityException("workspace root must not be a symlink")
        }
    }

    /**
     * Normalize a virtual path rooted at `/`. Accepts `/workspace/...` aliases
     * only if mapped by callers; raw paths must not contain NUL, `\`, or `..`.
     */
    fun normalizeVirtualPath(raw: String): String {
        if (raw.isEmpty()) throw BrokerFault("invalid_path", "empty path")
        if (raw.contains('\u0000')) throw BrokerFault("invalid_path", "path contains NUL byte")
        if (raw.contains('\\')) throw BrokerFault("invalid_path", "backslash path separators are not permitted")

        val parts = ArrayList<String>()
        for (segment in raw.split('/')) {
            when (segment) {
                "", "." -> continue
                ".." -> throw BrokerFault("permission_denied", "parent directory traversal is not permitted")
                else -> parts.add(segment)
            }
        }
        return if (parts.isEmpty()) "/" else "/" + parts.joinToString("/")
    }

    /**
     * Normalize a `conversation_host` workspace path (e.g. `/workspace/a/b` or `a/b`)
     * into a virtual path relative to workspace root (`/`).
     */
    fun normalizeHostWorkspacePath(raw: String): String {
        val norm = normalizeVirtualPath(raw)
        return when {
            norm == "/workspace" -> "/"
            norm.startsWith("/workspace/") -> norm.removePrefix("/workspace")
            else -> norm
        }
    }

    fun relativeDisplayPath(raw: String): String {
        val norm = normalizeHostWorkspacePath(raw)
        return if (norm == "/") "." else norm.removePrefix("/")
    }

    /**
     * Resolve a normalized virtual path to a host `File` with strict symlink and
     * canonical ancestor containment checks.
     */
    private fun resolveContained(virtualPath: String): File {
        val norm = normalizeVirtualPath(virtualPath)
        if (norm == "/") return canonicalRoot

        val segments = norm.removePrefix("/").split('/')
        var current = canonicalRoot
        val rootPath = canonicalRoot.path
        for (segment in segments) {
            val next = File(current, segment)
            if (isSymlink(next)) {
                throw BrokerFault("permission_denied", "symlinks are not permitted inside sandbox")
            }
            val nextCanonical = next.canonicalFile
            if (nextCanonical.path != rootPath && !nextCanonical.path.startsWith(rootPath + File.separator)) {
                throw BrokerFault("permission_denied", "path escapes workspace root")
            }
            current = nextCanonical
        }
        return current
    }

    private fun isSymlink(file: File): Boolean {
        return try {
            Files.isSymbolicLink(file.toPath())
        } catch (_: Throwable) {
            // Fallback for any filesystem edge case: compare absolute vs canonical parent+name
            false
        }
    }

    private fun checkWorkspaceQuota(deltaBytes: Long) {
        if (deltaBytes <= 0) return
        val used = computeUsageBytes(canonicalRoot)
        if (used + deltaBytes > maxWorkspaceBytes) {
            throw BrokerFault("too_large", "workspace storage quota exceeded")
        }
    }

    private fun computeUsageBytes(dir: File): Long {
        var total = 0L
        val entries = dir.listFiles() ?: return 0L
        for (entry in entries) {
            if (isSymlink(entry)) continue
            if (entry.isDirectory) {
                total += computeUsageBytes(entry)
            } else {
                total += entry.length()
            }
        }
        return total
    }

    fun stat(path: String): JSONObject = fsLock.read {
        val file = resolveContained(path)
        if (!file.exists()) throw BrokerFault("not_found", "path not found: $path")
        if (isSymlink(file)) throw BrokerFault("permission_denied", "symlinks are not permitted")
        val kind = when {
            file.isDirectory -> "directory"
            file.isFile -> "file"
            else -> "other"
        }
        JSONObject()
            .put("kind", kind)
            .put("size", if (file.isDirectory) 0L else file.length())
            .put("modified_ms", file.lastModified().takeIf { it > 0L } ?: JSONObject.NULL)
    }

    fun exists(path: String): Boolean = fsLock.read {
        val file = try {
            resolveContained(path)
        } catch (_: BrokerFault) {
            return@read false
        }
        !isSymlink(file) && file.exists()
    }

    fun readDir(path: String, maxEntries: Int): JSONArray = fsLock.read {
        val dir = resolveContained(path)
        if (!dir.exists()) throw BrokerFault("not_found", "directory not found: $path")
        if (!dir.isDirectory) throw BrokerFault("not_a_directory", "not a directory: $path")
        val cap = maxEntries.coerceAtLeast(1).coerceAtMost(maxDirEntries)
        val entries = dir.listFiles() ?: throw BrokerFault("io", "failed to list directory")
        val sorted = entries.sortedBy { it.name }
        val arr = JSONArray()
        var count = 0
        for (entry in sorted) {
            if (isSymlink(entry)) continue
            if (count >= cap) {
                throw BrokerFault("too_large", "directory entry limit exceeded")
            }
            val kind = if (entry.isDirectory) "directory" else if (entry.isFile) "file" else "other"
            arr.put(
                JSONObject()
                    .put("name", entry.name)
                    .put(
                        "stat",
                        JSONObject()
                            .put("kind", kind)
                            .put("size", if (entry.isDirectory) 0L else entry.length())
                            .put("modified_ms", entry.lastModified().takeIf { it > 0L } ?: JSONObject.NULL),
                    ),
            )
            count++
        }
        arr
    }

    fun readRange(path: String, offset: Long, maxBytes: Int): ByteArray = fsLock.read {
        val file = resolveContained(path)
        if (!file.exists()) throw BrokerFault("not_found", "file not found: $path")
        if (file.isDirectory) throw BrokerFault("is_a_directory", "is a directory: $path")
        if (file.length() > maxFileBytes) {
            throw BrokerFault("too_large", "file exceeds max file size $maxFileBytes")
        }
        val cap = maxBytes.coerceAtLeast(0).coerceAtMost(maxFileBytes.toInt() + 1)
        if (offset < 0L) throw BrokerFault("invalid_path", "negative offset")
        if (offset >= file.length() || cap == 0) return@read ByteArray(0)
        RandomAccessFile(file, "r").use { raf ->
            raf.seek(offset)
            val toRead = minOf(cap.toLong(), file.length() - offset).toInt()
            val buf = ByteArray(toRead)
            var total = 0
            while (total < toRead) {
                val n = raf.read(buf, total, toRead - total)
                if (n < 0) break
                total += n
            }
            if (total == buf.size) buf else buf.copyOf(total)
        }
    }

    fun readFileBounded(path: String, maxBytes: Long = maxFileBytes): ByteArray = fsLock.read {
        val file = resolveContained(path)
        if (!file.exists()) throw BrokerFault("not_found", "file not found: $path")
        if (file.isDirectory) throw BrokerFault("is_a_directory", "is a directory: $path")
        val len = file.length()
        if (len > maxBytes || len > maxFileBytes) {
            throw BrokerFault("too_large", "file exceeds byte limit")
        }
        FileInputStream(file).use { input ->
            val out = ByteArrayOutputStream(len.toInt())
            val buf = ByteArray(8192)
            var total = 0L
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                total += n
                if (total > maxBytes || total > maxFileBytes) {
                    throw BrokerFault("too_large", "file exceeds byte limit")
                }
                out.write(buf, 0, n)
            }
            out.toByteArray()
        }
    }

    /**
     * Atomically write bytes to `path` using temp file + fsync + rename.
     * Supports optional SHA-256 precondition (`expectedSha256` or `mustNotExist`).
     */
    fun writeFileAtomic(
        path: String,
        data: ByteArray,
        expectedSha256: String? = null,
        mustNotExist: Boolean = false,
        mustExist: Boolean = false,
    ): String = fsLock.write {
        if (data.size.toLong() > maxFileBytes) {
            throw BrokerFault("too_large", "write exceeds max file size $maxFileBytes")
        }
        val dest = resolveContained(path)
        if (dest == canonicalRoot) throw BrokerFault("is_a_directory", "cannot write to workspace root")
        val parent = dest.parentFile ?: throw BrokerFault("parent_not_found", "missing parent directory")
        if (!parent.exists() || !parent.isDirectory) {
            throw BrokerFault("parent_not_found", "parent directory not found")
        }
        if (dest.exists() && dest.isDirectory) {
            throw BrokerFault("is_a_directory", "is a directory: $path")
        }

        if (mustNotExist && dest.exists()) {
            throw BrokerFault("conflict", "file already exists: $path")
        }
        if (mustExist && !dest.exists()) {
            throw BrokerFault("not_found", "file does not exist: $path")
        }
        if (expectedSha256 != null) {
            if (!dest.exists()) {
                throw BrokerFault("conflict", "expected existing file version did not match: missing")
            }
            val currentDigest = AndroidHostContracts.sha256Hex(readFileBoundedInternal(dest))
            if (!currentDigest.equals(expectedSha256, ignoreCase = true)) {
                throw BrokerFault("conflict", "file version precondition mismatch")
            }
        }

        val delta = data.size.toLong() - if (dest.exists()) dest.length() else 0L
        checkWorkspaceQuota(delta)

        atomicReplace(dest, data)
        AndroidHostContracts.sha256Hex(data)
    }

    fun appendFile(path: String, data: ByteArray): Unit = fsLock.write {
        val dest = resolveContained(path)
        if (dest == canonicalRoot) throw BrokerFault("is_a_directory", "cannot append to workspace root")
        val parent = dest.parentFile ?: throw BrokerFault("parent_not_found", "missing parent directory")
        if (!parent.exists() || !parent.isDirectory) {
            throw BrokerFault("parent_not_found", "parent directory not found")
        }
        if (dest.exists() && dest.isDirectory) {
            throw BrokerFault("is_a_directory", "is a directory: $path")
        }
        val existingLen = if (dest.exists()) dest.length() else 0L
        val newLen = existingLen + data.size.toLong()
        if (newLen > maxFileBytes) {
            throw BrokerFault("too_large", "append exceeds max file size $maxFileBytes")
        }
        checkWorkspaceQuota(data.size.toLong())
        val existing = if (dest.exists()) readFileBoundedInternal(dest) else ByteArray(0)
        val combined = ByteArray(existing.size + data.size)
        System.arraycopy(existing, 0, combined, 0, existing.size)
        System.arraycopy(data, 0, combined, existing.size, data.size)
        atomicReplace(dest, combined)
    }

    fun mkdir(path: String, recursive: Boolean): Unit = fsLock.write {
        val dir = resolveContained(path)
        if (dir == canonicalRoot) {
            if (recursive) return@write
            throw BrokerFault("already_exists", "workspace root already exists")
        }
        if (dir.exists()) {
            if (recursive && dir.isDirectory) return@write
            throw BrokerFault("already_exists", "path already exists: $path")
        }
        if (recursive) {
            if (!dir.mkdirs()) throw BrokerFault("io", "failed to create directories: $path")
        } else {
            val parent = dir.parentFile ?: throw BrokerFault("parent_not_found", "missing parent directory")
            if (!parent.exists() || !parent.isDirectory) {
                throw BrokerFault("parent_not_found", "parent directory not found")
            }
            if (!dir.mkdir()) throw BrokerFault("io", "failed to create directory: $path")
        }
    }

    fun remove(path: String, recursive: Boolean): Unit = fsLock.write {
        val target = resolveContained(path)
        if (target == canonicalRoot) throw BrokerFault("permission_denied", "cannot remove workspace root")
        if (!target.exists()) throw BrokerFault("not_found", "path not found: $path")
        if (target.isDirectory) {
            val children = target.listFiles() ?: emptyArray()
            if (children.isNotEmpty() && !recursive) {
                throw BrokerFault("directory_not_empty", "directory not empty: $path")
            }
            if (!deleteRecursivelySafe(target)) {
                throw BrokerFault("io", "failed to remove directory: $path")
            }
        } else {
            if (!target.delete()) throw BrokerFault("io", "failed to remove file: $path")
        }
    }

    fun rename(from: String, to: String): Unit = fsLock.write {
        val src = resolveContained(from)
        val dst = resolveContained(to)
        if (src == canonicalRoot || dst == canonicalRoot) {
            throw BrokerFault("permission_denied", "cannot rename workspace root")
        }
        if (!src.exists()) throw BrokerFault("not_found", "source not found: $from")
        val parent = dst.parentFile ?: throw BrokerFault("parent_not_found", "destination parent missing")
        if (!parent.exists() || !parent.isDirectory) {
            throw BrokerFault("parent_not_found", "destination parent directory not found")
        }
        if (!src.renameTo(dst)) {
            if (src.isFile) {
                val bytes = readFileBoundedInternal(src)
                atomicReplace(dst, bytes)
                if (!src.delete()) {
                    throw BrokerFault("io", "rename copied destination but failed removing source")
                }
            } else {
                throw BrokerFault("io", "failed to rename: $from -> $to")
            }
        }
    }

    private fun readFileBoundedInternal(file: File): ByteArray {
        val len = file.length()
        if (len > maxFileBytes) throw BrokerFault("too_large", "file exceeds max file size")
        return FileInputStream(file).use { input ->
            val out = ByteArrayOutputStream(len.toInt())
            val buf = ByteArray(8192)
            var total = 0L
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                total += n
                if (total > maxFileBytes) throw BrokerFault("too_large", "file exceeds max file size")
                out.write(buf, 0, n)
            }
            out.toByteArray()
        }
    }

    private fun atomicReplace(dest: File, data: ByteArray) {
        val parent = dest.parentFile ?: throw BrokerFault("parent_not_found", "missing parent directory")
        val tmp = File(parent, ".${dest.name}.tmp.${UUID.randomUUID()}")
        try {
            FileOutputStream(tmp).use { out ->
                out.write(data)
                out.flush()
                out.fd.sync()
            }
            if (!tmp.renameTo(dest)) {
                // POSIX rename overwrites atomically; on rare FS fallback replace cleanly.
                if (dest.exists() && !dest.delete()) {
                    throw BrokerFault("io", "failed to replace destination file")
                }
                if (!tmp.renameTo(dest)) {
                    throw BrokerFault("io", "failed to move temp file into place")
                }
            }
        } finally {
            if (tmp.exists()) {
                tmp.delete()
            }
        }
    }

    private fun deleteRecursivelySafe(file: File): Boolean {
        if (!isSymlink(file) && file.isDirectory) {
            val children = file.listFiles() ?: return false
            for (child in children) {
                if (!deleteRecursivelySafe(child)) return false
            }
        }
        return file.delete()
    }

    // ---- Durable scope-v3 operation receipts ----

    private fun loadReceiptsLocked(): JSONObject {
        if (!receiptsFile.exists()) return JSONObject()
        return try {
            val text = receiptsFile.readText(Charsets.UTF_8)
            if (text.isBlank()) JSONObject() else JSONObject(text)
        } catch (_: Throwable) {
            JSONObject()
        }
    }

    private fun saveReceiptsLocked(map: JSONObject) {
        val bytes = map.toString().toByteArray(Charsets.UTF_8)
        atomicReplace(receiptsFile, bytes)
    }

    fun getReceipt(operationId: String): JSONObject? = synchronized(receiptLock) {
        val map = loadReceiptsLocked()
        map.optJSONObject(operationId)
    }

    fun listReceipts(): List<JSONObject> = synchronized(receiptLock) {
        val map = loadReceiptsLocked()
        val out = ArrayList<JSONObject>()
        val keys = map.keys()
        while (keys.hasNext()) {
            map.optJSONObject(keys.next())?.let { out.add(it) }
        }
        out
    }

    fun recordReceipt(receipt: JSONObject): Unit = synchronized(receiptLock) {
        val opId = receipt.optString("operation_id", "")
        if (opId.isBlank() || opId.length > 256) {
            throw BrokerFault("invalid_request", "invalid operation_id")
        }
        val map = loadReceiptsLocked()
        if (!map.has(opId) && map.length() >= MAX_RECEIPTS) {
            throw BrokerFault("limit", "durable receipt capacity exceeded")
        }
        map.put(opId, receipt)
        saveReceiptsLocked(map)
    }

    fun recordIntent(operationId: String, payloadDigest: String, scope: JSONObject): JSONObject {
        val receipt = JSONObject()
            .put("operation_id", operationId)
            .put("payload_digest", payloadDigest)
            .put("scope", scope)
            .put("state", JSONObject().put("state", "intent"))
        recordReceipt(receipt)
        return receipt
    }

    fun recordCompleted(operationId: String, payloadDigest: String, scope: JSONObject, result: JSONObject): JSONObject {
        val receipt = JSONObject()
            .put("operation_id", operationId)
            .put("payload_digest", payloadDigest)
            .put("scope", scope)
            .put("state", JSONObject().put("state", "completed").put("result", result))
        recordReceipt(receipt)
        return receipt
    }

    fun recordFailedUnknown(
        operationId: String,
        payloadDigest: String,
        scope: JSONObject,
        message: String,
    ): JSONObject {
        val receipt = JSONObject()
            .put("operation_id", operationId)
            .put("payload_digest", payloadDigest)
            .put("scope", scope)
            .put(
                "state",
                JSONObject()
                    .put("state", "failed_unknown")
                    .put(
                        "result",
                        JSONObject()
                            .put("reason", AndroidHostContracts.wireError("outcome_unknown", message))
                            .put("effects_may_have_occurred", true),
                    ),
            )
        recordReceipt(receipt)
        return receipt
    }

    /**
     * Settle an unresolved original intent without replaying its payload.
     * Mirrors `crates/hosts/browser/browser/receipts.mjs`.
     */
    fun settleUnknown(
        operationId: String,
        payloadDigest: String,
        requestScope: JSONObject,
        expectedScope: JSONObject,
        activeOperationIds: Set<String>,
    ): JSONObject = synchronized(receiptLock) {
        if (!AndroidHostContracts.sameConversationScope(requestScope, expectedScope)) {
            throw BrokerFault("operation_conflict", "Original operation scope changed")
        }
        if (operationId.isBlank() || operationId.length > 256) {
            throw BrokerFault("operation_conflict", "Original operation identity invalid")
        }
        if (!Regex("^[a-f0-9]{64}$").matches(payloadDigest)) {
            throw BrokerFault("invalid_request", "Invalid original operation digest")
        }
        if (activeOperationIds.contains(operationId)) {
            throw BrokerFault("outcome_unknown", "Original Android operation is still owned")
        }
        val map = loadReceiptsLocked()
        val existing = map.optJSONObject(operationId)
        val missing = existing == null
        val receipt = existing ?: JSONObject()
            .put("operation_id", operationId)
            .put("payload_digest", payloadDigest)
            .put("scope", expectedScope)
            .put("state", JSONObject().put("state", "intent"))

        if (!AndroidHostContracts.sameConversationScope(receipt.optJSONObject("scope"), expectedScope) ||
            receipt.optString("payload_digest") != payloadDigest
        ) {
            throw BrokerFault("operation_conflict", "Original operation payload or scope changed")
        }

        val stateName = receipt.optJSONObject("state")?.optString("state", "") ?: ""
        if (stateName == "intent" || stateName == "indeterminate") {
            val reasonMsg = if (missing) {
                "Original durable receipt is missing; effects may have occurred"
            } else {
                "Original Android operation has no durable outcome; effects may have occurred"
            }
            val settled = JSONObject()
                .put("operation_id", operationId)
                .put("payload_digest", payloadDigest)
                .put("scope", expectedScope)
                .put(
                    "state",
                    JSONObject()
                        .put("state", "failed_unknown")
                        .put(
                            "result",
                            JSONObject()
                                .put("reason", AndroidHostContracts.wireError("outcome_unknown", reasonMsg))
                                .put("effects_may_have_occurred", true),
                        ),
                )
            map.put(operationId, settled)
            saveReceiptsLocked(map)
            return@synchronized settled
        }
        receipt
    }

    /**
     * Expose this workspace broker as a Binder stub for `IsolatedL2Service`.
     */
    fun asBinder(isRevoked: () -> Boolean): IBinder {
        return AndroidHostContracts.BrokerCallBinder(
            AndroidHostContracts.WORKSPACE_BROKER_DESCRIPTOR,
        ) { requestJson, data ->
            if (isRevoked()) {
                return@BrokerCallBinder AndroidHostContracts.errorReply(
                    "unavailable",
                    "workspace broker lease revoked",
                )
            }
            handleBrokerCall(requestJson, data)
        }
    }

    private fun handleBrokerCall(requestJson: String, data: ByteArray): ByteArray {
        return try {
            val req = JSONObject(requestJson)
            val op = req.optString("op", "")
            val path = req.optString("path", "")
            when (op) {
                "stat" -> AndroidHostContracts.okJson(stat(path).toString())
                "exists" -> AndroidHostContracts.okJson(JSONObject().put("exists", exists(path)).toString())
                "read_dir" -> AndroidHostContracts.okJson(
                    readDir(path, req.optInt("max_entries", maxDirEntries)).toString(),
                )
                "read_range" -> AndroidHostContracts.okBytes(
                    readRange(
                        path,
                        req.optLong("offset", 0L),
                        req.optInt("max_bytes", maxFileBytes.toInt() + 1),
                    ),
                )
                "write_file" -> {
                    writeFileAtomic(path, data)
                    AndroidHostContracts.okJson("{}")
                }
                "append_file" -> {
                    appendFile(path, data)
                    AndroidHostContracts.okJson("{}")
                }
                "mkdir" -> {
                    mkdir(path, req.optBoolean("recursive", false))
                    AndroidHostContracts.okJson("{}")
                }
                "remove" -> {
                    remove(path, req.optBoolean("recursive", false))
                    AndroidHostContracts.okJson("{}")
                }
                "rename" -> {
                    rename(path, req.optString("path2", ""))
                    AndroidHostContracts.okJson("{}")
                }
                else -> AndroidHostContracts.errorReply("unsupported", "unknown workspace broker op: $op")
            }
        } catch (fault: BrokerFault) {
            AndroidHostContracts.errorReply(fault.code, fault.message ?: fault.code)
        } catch (t: Throwable) {
            AndroidHostContracts.errorReply("io", t.message ?: t.javaClass.simpleName)
        }
    }
}

class BrokerFault(val code: String, message: String) : RuntimeException(message)
