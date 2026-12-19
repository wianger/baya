package dev.wianger.collie.core

import android.content.Context
import android.os.LocaleList
import android.util.Log
import android.util.LruCache
import androidx.core.content.edit
import dev.wianger.collie.core.link.Links
import dev.wianger.collie.core.link.Presences
import dev.wianger.collie.core.notify.LiveApprovals
import dev.wianger.collie.core.notify.Turns
import dev.wianger.collie.ffi.Answer
import dev.wianger.collie.ffi.ApprovalView
import dev.wianger.collie.ffi.CollieCore
import dev.wianger.collie.ffi.CoreException
import dev.wianger.collie.ffi.CoreListener
import dev.wianger.collie.ffi.FileView
import dev.wianger.collie.ffi.HostView
import dev.wianger.collie.ffi.RunAgentArg
import dev.wianger.collie.ffi.RunView
import dev.wianger.collie.ffi.SessionPatch
import dev.wianger.collie.ffi.SessionRow
import dev.wianger.collie.ffi.TermView
import dev.wianger.collie.ffi.TerminalException
import dev.wianger.collie.ffi.UnreachedView
import dev.wianger.collie.ffi.resetHosts
import dev.wianger.collie.ffi.setTerminalFonts
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.flow.updateAndGet
import kotlinx.coroutines.launch

/** What a call that waits on the host can come to. */
sealed interface Got<out T> {
    data class Ok<T>(
        val value: T,
    ) : Got<T>

    data class Failed(
        val why: String,
    ) : Got<Nothing>
}

/**
 * The process's one Rust core: every host of the Tailnet and what they
 * say, as `StateFlow`s, and every call the app makes of them. Started on
 * first use with the app's files.
 */
class Collie private constructor(
    app: Context,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    private val hostsState = MutableStateFlow(HostsState())
    val hosts: StateFlow<HostsState> = hostsState.asStateFlow()

    private val byHost = MutableStateFlow<Map<String, Map<String, SessionSummary>>>(emptyMap())
    private val inboxState = MutableStateFlow<List<SessionSummary>>(emptyList())

    /** Every host's sessions, the latest first. */
    val inbox: StateFlow<List<SessionSummary>> = inboxState.asStateFlow()

    private val runsByHost = MutableStateFlow<Map<String, Map<String, Run>>>(emptyMap())
    private val runsState = MutableStateFlow<List<Run>>(emptyList())

    /** Every host's parallel runs, the latest first. */
    val runs: StateFlow<List<Run>> = runsState.asStateFlow()

    private val approvalsState = MutableStateFlow<List<Approval>>(emptyList())

    /** Every approval waiting, on every host, the soonest to expire first. */
    val approvals: StateFlow<List<Approval>> = approvalsState.asStateFlow()

    private val terminalsState = MutableStateFlow<Map<String, HostTerminals>>(emptyMap())

    /** The terminals of each host whose list is followed. */
    val terminals: StateFlow<Map<String, HostTerminals>> = terminalsState.asStateFlow()

    private val detachedState = MutableStateFlow<Map<Pair<String, Int>, String>>(emptyMap())

    /** Why a host detached this device from a terminal, by host and terminal, until it is opened again. */
    val detached: StateFlow<Map<Pair<String, Int>, String>> = detachedState.asStateFlow()

    private val seenToState = MutableStateFlow<List<ShellsSeenTo>>(emptyList())

    /** How the shells of sessions deleted from here came out at last, oldest first, until each is [shown]. */
    val seenTo: StateFlow<List<ShellsSeenTo>> = seenToState.asStateFlow()

    /** [done] was shown to the user. */
    fun shown(done: ShellsSeenTo) = seenToState.update { it - done }

    private val prefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val renderPrefsState = MutableStateFlow(readRenderPrefs())

    /** How terminals are drawn, as the person set it. */
    val renderPrefs: StateFlow<RenderPrefs> = renderPrefsState.asStateFlow()

    @Volatile
    private var fontsSet = false

    private val answers = Waiters<Outcome>()
    private val uploads = Waiters<Got<String>>()
    private val blobs = Waiters<Got<ByteArray>>()
    private val patches = Waiters<Got<Patch>>()
    private val files = Waiters<Got<FileRead>>()

    /** Copies of files the viewer was opened on, by key: in memory only, as the logs they came from are kept. */
    private val captured = java.util.concurrent.ConcurrentHashMap<String, Captured>()

    /** Terminal images as their terminals drew them, the last few opened: what a viewer shows first. */
    private val previews =
        object : LinkedHashMap<String, android.graphics.Bitmap>(8, 0.75f, true) {
            override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, android.graphics.Bitmap>) = size > 4
        }

    /** Keeps [bitmap], terminal image [key] of [host] as drawn, for the viewer about to open it. */
    fun holdPreview(
        host: String,
        key: String,
        bitmap: android.graphics.Bitmap,
    ) = synchronized(previews) { previews["$host/$key"] = bitmap }

    /** What [source] of [host] was drawn as, if it is a terminal image opened lately. */
    fun preview(
        host: String,
        source: FileSource,
    ): android.graphics.Bitmap? =
        (source as? FileSource.TermImage)?.let { synchronized(previews) { previews["$host/${it.key}"] } }

    private val started = Waiters<Got<Int>>()

    private val killed = Waiters<Got<Unit>>()
    private val edits = Waiters<Got<Unit>>()

    private val open = HashMap<Pair<String, String>, OpenSession>()

    private val cache =
        object : LruCache<String, ByteArray>(BLOB_CACHE_BYTES) {
            override fun sizeOf(
                key: String,
                value: ByteArray,
            ) = value.size
        }

    private val core = CollieCore.start(app.filesDir.absolutePath, Listener())

    init {
        val turns = Turns(app)
        scope.launch { inbox.collect { turns.show(it) } }
        // Away, the links are checked less often and the phone sleeps.
        scope.launch { Presences.visible.collect { core.setForeground(it) } }
        Links.start(app, this)
        LiveApprovals.start(app, this)
    }

    /**
     * Links to [address], an IP address or MagicDNS name, from now on:
     * saved, or why not, and then nothing changed.
     */
    suspend fun addHost(address: String): Got<Unit> = edits.await { core.addHost(address) }

    /** Stops trying [address], one added that was not reached: saved, or why not. */
    suspend fun forgetAddress(address: String): Got<Unit> = edits.await { core.forgetAddress(address) }

    /**
     * Forgets host [id] and all the phone keeps of it: saved, or why not.
     * One still on the Tailnet comes back when another host next says so.
     */
    suspend fun forgetHost(id: String): Got<Unit> =
        try {
            edits.await { core.forgetHost(id) }
        } catch (e: CoreException) {
            Got.Failed(e.message.orEmpty())
        }

    /** Shows a session until every [close]: what the phone kept, then live. */
    fun open(
        host: String,
        session: String,
    ): StateFlow<SessionState> {
        val key = host to session
        val (flow, first) =
            synchronized(open) {
                val held = open.getOrPut(key) { OpenSession(MutableStateFlow(SessionState(host, session))) }
                held.holders += 1
                held.state to (held.holders == 1)
            }
        if (first) call { core.openSession(host, session) }
        return flow.asStateFlow()
    }

    fun close(
        host: String,
        session: String,
    ) {
        val key = host to session
        val last =
            synchronized(open) {
                val held = open[key] ?: return
                held.holders -= 1
                (held.holders == 0).also { if (it) open.remove(key) }
            }
        if (last) call { core.closeSession(host, session) }
    }

    suspend fun createSession(
        host: String,
        agent: String,
        directory: String?,
        repo: String?,
        base: String?,
        mode: String?,
        prompt: String,
        attachments: List<Attachment> = emptyList(),
    ) = ask {
        core.createSession(host, agent, directory, repo, base, mode, prompt, attachments.map { it.toFfi() })
    }

    /**
     * Prompts [session] with [draft], as prompt [id] ([newPromptId]): sent again with the same [id],
     * a prompt the host took already is not taken twice.
     */
    suspend fun prompt(
        host: String,
        session: String,
        id: String,
        draft: Draft,
        attachments: List<Attachment> = emptyList(),
    ) = ask {
        core.prompt(host, session, id, draft.text, draft.mentions.map { it.toFfi() }, attachments.map { it.toFfi() })
    }

    /** A new prompt's ID. */
    fun newPromptId(): String =
        dev.wianger.collie.ffi
            .newPromptId()

    suspend fun steer(
        host: String,
        session: String,
        turn: Int,
        draft: Draft,
        attachments: List<Attachment> = emptyList(),
    ) = ask {
        core.steer(
            host,
            session,
            turn.toUInt(),
            draft.text,
            draft.mentions.map { it.toFfi() },
            attachments.map { it.toFfi() },
        )
    }

    /** [session]'s files best matching [query], as a picker shows them; [Outcome.Files]. */
    suspend fun findFiles(
        host: String,
        session: String,
        query: String,
        limit: Int = FILES_SHOWN,
    ) = ask { core.findFiles(host, session, query, limit.toUShort()) }

    suspend fun cancel(
        host: String,
        session: String,
        turn: Int,
    ) = ask { core.cancel(host, session, turn.toUInt()) }

    suspend fun abort(
        host: String,
        session: String,
    ) = ask { core.abort(host, session) }

    suspend fun setChoice(
        host: String,
        session: String,
        option: String,
        value: String,
    ) = ask { core.setChoice(host, session, option, value) }

    suspend fun setSwitch(
        host: String,
        session: String,
        option: String,
        value: Boolean,
    ) = ask { core.setSwitch(host, session, option, value) }

    suspend fun shutDown(
        host: String,
        session: String,
    ) = ask { core.shutDown(host, session) }

    suspend fun resume(
        host: String,
        session: String,
    ) = ask { core.resume(host, session) }

    /** Deletes [session]; its shells tagged in [stopShells] are stopped, the others kept as the user's own. */
    suspend fun delete(
        host: String,
        session: String,
        stopShells: List<String> = emptyList(),
    ) = ask { core.delete(host, session, stopShells) }

    /**
     * Asks [host] to see to the shells of [session], deleted from here and given up on, again:
     * [Outcome.Deleted] as the try ends, the host trying on its own for a while after.
     */
    suspend fun retryShellCleanup(
        host: String,
        session: String,
    ) = ask { core.retryShellCleanup(host, session) }

    /** Asks [host] for its desktop, its main screen as it is: [Outcome.Screen] once its streamer is ready. */
    suspend fun screenStart(host: String) = ask { core.screenStart(host) }

    /**
     * Has [host] enter [pin] for this phone's pairing with its streamer, named [attempt], under the
     * [hold] its start gave: done once the streamer keeps that pairing and no older one of this phone's.
     */
    suspend fun screenPair(
        host: String,
        hold: ULong,
        pin: String,
        attempt: ULong,
    ) = ask { core.screenPair(host, hold, pin, attempt) }

    /** Done with [host]'s desktop held by [hold]: a later start's stream goes on. */
    suspend fun screenStop(
        host: String,
        hold: ULong,
    ) = ask { core.screenStop(host, hold) }

    suspend fun search(
        host: String,
        query: String,
        limit: Int = SEARCH_LIMIT,
    ) = ask { core.search(host, query, limit.toUInt()) }

    /** The sessions [agent] keeps itself on [host] ([only]: one directory's). */
    suspend fun importable(
        host: String,
        agent: String,
        only: String? = null,
    ) = ask { core.importable(host, agent, only) }

    /** Makes a session of [host]'s of [agentSession], with its history; [Outcome.Created] once it is live. */
    suspend fun import(
        host: String,
        agent: String,
        agentSession: String,
        only: String? = null,
    ) = ask { core.import(host, agent, agentSession, only) }

    /**
     * A page of what [session] changed in its workspace: the first with [at] null, the next with
     * the [Changes.at] the first gave and the files already had; [Outcome.ChangesPage].
     */
    suspend fun changes(
        host: String,
        session: String,
        at: String? = null,
        after: Int = 0,
    ) = ask { core.changes(host, session, at, after.toUInt()) }

    /**
     * Lands what stopped [session]'s worktree holds, still the state [at] its changes were listed
     * at: committed with [message] on its own branch and, with [integrate], brought into the branch
     * it came from; [Outcome.Landed].
     */
    suspend fun land(
        host: String,
        session: String,
        at: String,
        message: String,
        integrate: Boolean,
    ) = ask { core.land(host, session, at, message, integrate) }

    /**
     * What throwing stopped [session]'s worktree away would lose ([Outcome.Discarding]) with
     * [accept] null; with the token that gave, throws it away and closes the session while it still
     * holds just that ([Outcome.Discarded]), else refuses with [Why.WorkspaceChanged].
     */
    suspend fun discard(
        host: String,
        session: String,
        accept: String?,
    ) = ask { core.discard(host, session, accept) }

    /**
     * Gives [prompt] to [agents] on [host] at once, each in a new worktree of [repo] from [base];
     * [run] is [newRunId]'s, the same for every retry. [Outcome.RunKept] once the host keeps it.
     */
    suspend fun createRun(
        host: String,
        run: String,
        agents: List<RunAgent>,
        repo: String,
        base: String?,
        prompt: String,
        attachments: List<Attachment> = emptyList(),
    ) = ask {
        core.createRun(
            host,
            run,
            agents.map { RunAgentArg(it.agent, it.count.toUByte(), it.mode) },
            repo,
            base,
            prompt,
            attachments.map { it.toFfi() },
        )
    }

    /** No more of [run]'s members start; [Outcome.RunKept]. */
    suspend fun cancelRun(
        host: String,
        run: String,
    ) = ask { core.cancelRun(host, run) }

    /** Forgets [run], none of whose members has a session. */
    suspend fun forgetRun(
        host: String,
        run: String,
    ) = ask { core.forgetRun(host, run) }

    /** [run]'s members compared as they are now; [Outcome.Summary]. */
    suspend fun runSummary(
        host: String,
        run: String,
    ) = ask { core.runSummary(host, run) }

    /** The patch of [file] in the listing of [session]'s changes at [at]; stops when no one waits. */
    suspend fun patch(
        host: String,
        session: String,
        at: String,
        file: FileChange,
    ): Got<Patch> =
        try {
            patches.await(cancel = core::cancelFetch) { core.fetchPatch(host, session, at, file.path, file.from) }
        } catch (e: CoreException) {
            Got.Failed(e.message.orEmpty())
        }

    private val forComposers = MutableStateFlow<Map<String, Draft>>(emptyMap())

    /** Adds [draft] to the end of what [session]'s composer holds, once it is open. */
    fun addToComposer(
        host: String,
        session: String,
        draft: Draft,
    ) = forComposers.update { waiting ->
        val key = "$host/$session"
        waiting + (key to (waiting[key]?.plus(draft) ?: draft))
    }

    /** What waits to be added to [session]'s composer; [tookForComposer] once it is. */
    fun forComposer(
        host: String,
        session: String,
    ): Flow<Draft?> = forComposers.map { it["$host/$session"] }.distinctUntilChanged()

    fun tookForComposer(
        host: String,
        session: String,
    ) = forComposers.update { it - "$host/$session" }

    /** Holds [copy] for a viewer to open: the source it opens. */
    fun capture(copy: Captured): FileSource.Captured {
        val key =
            java.util.UUID
                .randomUUID()
                .toString()
        captured[key] = copy
        return FileSource.Captured(key, copy.name)
    }

    /** The copy [source] holds, while it is held. */
    fun captured(source: FileSource.Captured): Captured? = captured[source.key]

    /**
     * [source] read on [host] for a viewer: a text's lines around [line] when given, an image whole, or
     * what a binary is. Stops when no one waits.
     */
    suspend fun readFile(
        host: String,
        source: FileSource,
        line: Int? = null,
    ): Got<FileRead> {
        if (source is FileSource.Captured) {
            val copy = captured[source.key] ?: return Got.Failed("This copy is no longer held: open it again.")
            return Got.Ok(
                FileRead(
                    FileContent.Text(copy.text, 1, false),
                    copy.text
                        .toByteArray()
                        .size
                        .toLong(),
                    false,
                ),
            )
        }
        if (source is FileSource.TermImage) {
            return try {
                files.await(cancel = core::cancelFetch) {
                    core.readTermImage(host, source.terminal.toUInt(), source.key)
                }
            } catch (e: CoreException) {
                Got.Failed(e.message.orEmpty())
            }
        }
        val arg = source.toFfi() ?: return Got.Failed("Nothing to read.")
        return try {
            files.await(cancel = core::cancelFetch) { core.readFile(host, arg, line?.coerceAtLeast(1)?.toUInt()) }
        } catch (e: CoreException) {
            Got.Failed(e.message.orEmpty())
        }
    }

    /** Decides [approval]: [choice] is one of its choices' IDs, `null` cancels it. */
    suspend fun resolve(
        approval: Approval,
        choice: String?,
    ) = resolve(approval.host, approval.session, approval.requestId, approval.fenceEpoch, choice)

    /** Decides request [requestId] of [session] on [host], asked at [fenceEpoch]; see the other [resolve]. */
    suspend fun resolve(
        host: String,
        session: String,
        requestId: String,
        fenceEpoch: Int,
        choice: String?,
    ) = ask { core.resolve(host, session, requestId, fenceEpoch.toUInt(), choice) }

    /** Stores [bytes] on [host]; the blob's ID, to attach to a prompt. */
    suspend fun upload(
        host: String,
        mime: String,
        bytes: ByteArray,
    ): Got<String> =
        try {
            uploads.await { core.upload(host, mime, bytes) }
        } catch (e: CoreException) {
            Got.Failed(e.message.orEmpty())
        }

    /** A blob's bytes, from the cache or pulled from its host. */
    suspend fun blob(ref: BlobRef): Got<ByteArray> {
        cache.get(ref.blob)?.let { return Got.Ok(it) }
        val pulled =
            try {
                // Not shown any more: the host stops sending it.
                blobs.await(cancel = core::cancelFetch) { core.fetchBlob(ref.host, ref.blob, ref.size.toULong()) }
            } catch (e: CoreException) {
                Got.Failed(e.message.orEmpty())
            }
        if (pulled is Got.Ok) cache.put(ref.blob, pulled.value)
        return pulled
    }

    /** Follows [host]'s terminal list into [terminals], until as many [unfollowTerminals]. */
    fun followTerminals(host: String) = call { core.listTerminals(host) }

    /** One that followed [host]'s terminal list no longer does. */
    fun unfollowTerminals(host: String) = call { core.unlistTerminals(host) }

    /** [session]'s companion shell on [host]: found, chosen among, or opened. */
    suspend fun openShell(
        host: String,
        session: String,
    ) = ask { core.openShell(host, session) }

    /** Starts a terminal on [host]; its ID once it runs. */
    suspend fun runTerminal(
        host: String,
        cwd: String,
        argv: List<String>,
        cols: Int,
        rows: Int,
    ): Got<Int> =
        try {
            started.await { core.runTerminal(host, cwd, argv, cols.toUShort(), rows.toUShort()) }
        } catch (e: CoreException) {
            Got.Failed(e.message.orEmpty())
        }

    /** Ends [terminal] on [host]: done, or why not. */
    suspend fun killTerminal(
        host: String,
        terminal: Int,
    ): Got<Unit> =
        try {
            killed.await { core.killTerminal(host, terminal.toUInt()) }
        } catch (e: CoreException) {
            Got.Failed(e.message.orEmpty())
        }

    /**
     * Opens terminal [terminal] of [host] for drawing and attaches it;
     * [fonts] are read the first time. Close what it returns to detach.
     */
    fun openTerminal(
        host: String,
        terminal: Int,
        fontPx: Int,
        colors: TerminalColors,
        fonts: () -> TerminalFonts,
    ): Got<LiveTerminal> {
        synchronized(this) {
            if (!fontsSet) {
                val bundled = fonts()
                setTerminalFonts(bundled.regular, bundled.italic, bundled.symbols)
                fontsSet = true
            }
        }
        detachedState.update { it - (host to terminal) }
        val settings = renderSettings(fontPx, colors, renderPrefs.value)
        return try {
            Got.Ok(
                LiveTerminal { listener ->
                    core.openTerminal(
                        host,
                        terminal.toUInt(),
                        settings,
                        LocaleList.getDefault().toLanguageTags(),
                        listener,
                    )
                },
            )
        } catch (e: TerminalException) {
            Got.Failed(e.message.orEmpty())
        }
    }

    /** Keeps [prefs] for every terminal from now on. */
    fun setRenderPrefs(prefs: RenderPrefs) {
        renderPrefsState.value = prefs
        this.prefs.edit {
            putFloat(PREF_FONT_SP, prefs.fontSp)
            putBoolean(PREF_NO_VULKAN, prefs.disableVulkan)
            putBoolean(PREF_NO_GLES, prefs.disableGles)
        }
    }

    private fun readRenderPrefs() =
        RenderPrefs(
            fontSp =
                prefs
                    .getFloat(PREF_FONT_SP, RenderPrefs.DEFAULT_FONT_SP)
                    .coerceIn(RenderPrefs.MIN_FONT_SP, RenderPrefs.MAX_FONT_SP),
            disableVulkan = prefs.getBoolean(PREF_NO_VULKAN, false),
            disableGles = prefs.getBoolean(PREF_NO_GLES, false),
        )

    private suspend fun ask(call: () -> ULong): Outcome =
        try {
            answers.await(call = call)
        } catch (e: CoreException) {
            Outcome.Refused(Why.Other, e.message.orEmpty())
        }

    /** A call that only fails on malformed input, which is a bug here. */
    private fun call(call: () -> Unit) {
        try {
            call()
        } catch (e: CoreException) {
            Log.e(TAG, "the core refused a call", e)
        }
    }

    private class OpenSession(
        val state: MutableStateFlow<SessionState>,
    ) {
        var holders = 0
        var order: List<String> = emptyList()
        val entries = HashMap<String, Entry>()
        var config: List<ConfigOption> = emptyList()
    }

    private fun apply(patch: SessionPatch) {
        val held = synchronized(open) { open[patch.host to patch.session] } ?: return
        val host = patch.host
        synchronized(held) {
            patch.order?.let { order ->
                held.order = order
                held.entries.keys.retainAll(order.toSet())
            }
            for (changed in patch.changed) held.entries[changed.key] = changed.entry.toEntry(host)
            patch.config?.let { config -> held.config = config.map { it.toConfig() } }
            val (timeline, terminals) =
                foldTerminals(held.order.mapNotNull { key -> held.entries[key]?.let { TimelineRow(key, it) } })
            held.state.value =
                SessionState(
                    host = host,
                    id = patch.session,
                    phase = patch.phase.toPhase(),
                    title = patch.title,
                    activity = patch.activity,
                    runningTurn = patch.runningTurn?.toInt(),
                    lastStop = patch.lastStop?.toStop(),
                    timeline = timeline,
                    terminals = terminals,
                    config = held.config,
                    approvals = patch.approvals.map { it.toApproval() },
                    queued = patch.queued.map { it.toQueued(host) },
                    unopened = patch.unopened?.let { Unopened(it.why, it.gone) },
                    closed = patch.closed?.toClosed(),
                )
        }
    }

    private inner class Listener : CoreListener {
        override fun onHosts(
            hosts: List<HostView>,
            unreached: List<UnreachedView>,
            me: String?,
        ) = hostsState.update { state ->
            state.copy(
                hosts = hosts.map { it.toHost() },
                unreached = unreached.map { it.toUnreached() },
                me = me,
                loaded = true,
            )
        }

        override fun onSessions(
            host: String,
            upserted: List<SessionRow>,
            removed: List<String>,
        ) {
            val all =
                byHost.updateAndGet { hosts ->
                    val sessions =
                        hosts[host].orEmpty() - removed.toSet() + upserted.associate { it.id to it.toSummary() }
                    hosts + (host to sessions)
                }
            inboxState.value = all.values.flatMap { it.values }.sortedByDescending { it.updatedAtMs }
        }

        override fun onHostForgotten(host: String) {
            val sessions = byHost.updateAndGet { it - host }
            inboxState.value = sessions.values.flatMap { it.values }.sortedByDescending { it.updatedAtMs }
            val runs = runsByHost.updateAndGet { it - host }
            runsState.value = runs.values.flatMap { it.values }.sortedByDescending { it.createdAtMs }
            terminalsState.update { it - host }
            detachedState.update { all -> all.filterKeys { it.first != host } }
        }

        override fun onHostEdited(
            ticket: ULong,
            error: String?,
        ) = edits.settle(ticket, error?.let { Got.Failed(it) } ?: Got.Ok(Unit))

        override fun onRuns(
            host: String,
            upserted: List<RunView>,
            removed: List<String>,
        ) {
            val all =
                runsByHost.updateAndGet { hosts ->
                    val runs = hosts[host].orEmpty() - removed.toSet() + upserted.associate { it.id to it.toRun(host) }
                    hosts + (host to runs)
                }
            runsState.value = all.values.flatMap { it.values }.sortedByDescending { it.createdAtMs }
        }

        override fun onApprovals(approvals: List<ApprovalView>) {
            approvalsState.value = approvals.map { it.toApproval() }.sortedBy { it.expiresAtMs }
        }

        override fun onAnswer(
            ticket: ULong,
            answer: Answer,
        ) = answers.settle(ticket, answer.toOutcome())

        override fun onShellCleanup(
            host: String,
            session: String,
            outcome: Answer,
        ) {
            val end = outcome.toDeleteEnd() ?: return
            seenToState.update { it + ShellsSeenTo(host, session, end) }
        }

        override fun onSession(patch: SessionPatch) = apply(patch)

        override fun onTerms(
            host: String,
            terms: List<TermView>,
            unavailable: String?,
        ) = terminalsState.update { it + (host to HostTerminals(terms.map { t -> t.toTerminal() }, unavailable)) }

        override fun onTermStarted(
            ticket: ULong,
            term: UInt?,
            error: String?,
        ) = started.settle(ticket, term?.let { Got.Ok(it.toInt()) } ?: Got.Failed(error.orEmpty()))

        override fun onTermKilled(
            ticket: ULong,
            error: String?,
        ) = killed.settle(ticket, error?.let { Got.Failed(it) } ?: Got.Ok(Unit))

        override fun onTermDetached(
            host: String,
            term: UInt,
            why: String,
        ) = detachedState.update { it + ((host to term.toInt()) to why) }

        override fun onUploaded(
            ticket: ULong,
            blob: String?,
            error: String?,
        ) = uploads.settle(ticket, blob?.let { Got.Ok(it) } ?: Got.Failed(error.orEmpty()))

        override fun onBlob(
            ticket: ULong,
            bytes: ByteArray?,
            error: String?,
        ) = blobs.settle(ticket, bytes?.let { Got.Ok(it) } ?: Got.Failed(error.orEmpty()))

        override fun onPatch(
            ticket: ULong,
            patch: String?,
            cut: Boolean,
            error: String?,
        ) = patches.settle(ticket, patch?.let { Got.Ok(Patch(it, cut)) } ?: Got.Failed(error.orEmpty()))

        override fun onFile(
            ticket: ULong,
            file: FileView?,
            error: String?,
        ) = files.settle(ticket, file?.let { Got.Ok(it.toRead()) } ?: Got.Failed(error.orEmpty()))
    }

    companion object {
        private const val TAG = "Collie"

        /** The most files a picker's query is answered with. */
        const val FILES_SHOWN = 30
        private const val PREFS = "terminal"
        private const val PREF_FONT_SP = "font_sp"
        private const val PREF_NO_VULKAN = "no_vulkan"
        private const val PREF_NO_GLES = "no_gles"
        private const val SEARCH_LIMIT = 50
        private const val BLOB_CACHE_BYTES = 32 * 1024 * 1024

        @Volatile
        private var instance: Collie? = null

        fun get(context: Context): Collie =
            instance ?: synchronized(this) {
                instance ?: Collie(context.applicationContext).also { instance = it }
            }

        /**
         * The core, or why it cannot start: hosts stored by another build,
         * which only [resetHosts] gets past.
         */
        fun boot(context: Context): Boot =
            try {
                Boot.Ready(get(context))
            } catch (e: CoreException.StaleHosts) {
                Boot.StaleHosts(found = e.found, expected = e.expected)
            }

        /** Deletes the hosts the phone stored; see [boot]. */
        fun resetHosts(context: Context): Got<Unit> =
            try {
                resetHosts(context.applicationContext.filesDir.absolutePath)
                Got.Ok(Unit)
            } catch (e: CoreException) {
                Got.Failed(e.message.orEmpty())
            }
    }
}

/** How starting the core went. */
sealed interface Boot {
    data class Ready(
        val collie: Collie,
    ) : Boot

    /** The hosts were stored by another build of the app. */
    data class StaleHosts(
        val found: String,
        val expected: String,
    ) : Boot
}

/**
 * Calls whose answers come later, by ticket. An answer may beat its waiter (given while the call is
 * made, on its own thread); one for a waiter that gave up is dropped, never kept.
 */
private class Waiters<T> {
    private val waiting = HashMap<ULong, CompletableDeferred<T>>()
    private val early = HashMap<ULong, T>()

    /** Tickets no one waits for any more, the latest few: their answers go nowhere. */
    private val spent =
        object : LinkedHashSet<ULong>() {
            override fun add(element: ULong): Boolean {
                if (size >= 256) remove(first())
                return super.add(element)
            }
        }

    /**
     * What [call]'s ticket comes to. Cancelled meanwhile, [cancel] is told
     * the ticket no one waits for any more.
     */
    suspend fun await(
        cancel: (ULong) -> Unit = {},
        call: () -> ULong,
    ): T {
        val deferred = CompletableDeferred<T>()
        val ticket: ULong
        synchronized(this) {
            ticket = call()
            early.remove(ticket)?.let { return it }
            waiting[ticket] = deferred
        }
        try {
            return deferred.await()
        } catch (e: CancellationException) {
            val unanswered =
                synchronized(this) {
                    (waiting.remove(ticket) != null).also { if (it) spent.add(ticket) }
                }
            if (unanswered) cancel(ticket)
            throw e
        }
    }

    fun settle(
        ticket: ULong,
        value: T,
    ) {
        synchronized(this) {
            val waiter = waiting.remove(ticket)
            when {
                waiter != null -> waiter.complete(value)
                spent.remove(ticket) -> {}
                // Only while the call that made it is still being made.
                else -> if (early.size < 64) early[ticket] = value
            }
        }
    }
}
