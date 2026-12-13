package dev.wianger.collie.feature.session

import android.content.Context
import android.content.res.Resources
import android.graphics.ImageDecoder
import android.text.format.DateUtils
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.wianger.collie.core.BlobRef
import dev.wianger.collie.core.Block
import dev.wianger.collie.core.Captured
import dev.wianger.collie.core.ChoiceKind
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Entry
import dev.wianger.collie.core.FileSource
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Role
import dev.wianger.collie.core.ToolOutput
import dev.wianger.collie.core.pathOfFileUri
import dev.wianger.collie.ui.BreathingDot
import dev.wianger.collie.ui.CodeBlock
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieColors
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.CopyButton
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.Markdown
import dev.wianger.collie.ui.Shimmer
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.IOException
import java.nio.ByteBuffer
import kotlin.math.roundToInt
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/** Lines of command output shown before the rest is asked for. */
private const val TAIL_LINES = 12

/** The terminals one row runs, compared by what they hold, so a row redraws only when its own output moves. */
@Immutable
internal data class RowTerminals(
    val byId: Map<String, Entry.Command>,
)

@Composable
internal fun ShownEntry(
    shown: Shown,
    collie: Collie,
    rowTerminals: RowTerminals,
    devices: Devices,
    modifier: Modifier = Modifier,
    streaming: Boolean = false,
) {
    val terminals = rowTerminals.byId
    when (shown) {
        is Shown.Single -> TimelineEntry(shown.row.entry, collie, terminals, devices, modifier, streaming, shown.turn)
        is Shown.Run -> Run(shown, collie, terminals, modifier)
        is Shown.Settled -> Decided(shown.asked, shown.decided, devices, modifier)
    }
}

@Composable
internal fun TimelineEntry(
    entry: Entry,
    collie: Collie,
    terminals: Map<String, Entry.Command>,
    devices: Devices,
    modifier: Modifier = Modifier,
    streaming: Boolean = false,
    turn: TurnSummary? = null,
) {
    when (entry) {
        is Entry.Message -> Message(entry, collie, modifier, streaming, turn)
        is Entry.ToolCall -> ToolCall(entry, collie, terminals, modifier)
        is Entry.Plan -> Plan(entry, modifier)
        is Entry.Command -> Command(entry, modifier)
        is Entry.Compaction ->
            Foldable(
                stringResource(R.string.entry_compaction, entry.status),
                Icons.drawable.ic_list_checks,
                modifier,
            ) {
                Blocks(entry.summary, collie)
                entry.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            }
        is Entry.Asked ->
            Quiet(stringResource(R.string.entry_asked, entry.title), Icons.drawable.ic_triangle_alert, modifier)
        is Entry.Decided -> Decided(null, entry, devices, modifier)
        is Entry.Subagent ->
            Foldable(entry.title ?: stringResource(R.string.entry_subagent), Icons.drawable.ic_bot, modifier) {
                entry.description?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
                entry.activity?.let { Text(it, style = MaterialTheme.typography.labelSmall) }
            }
        is Entry.Notice -> Notice(entry, modifier)
        is Entry.Attachment -> Attachment(entry.ref, entry.mime, collie, modifier)
        // Folded away: it closes its turn.
        is Entry.TurnEnd -> {}
    }
}

@Composable
private fun Message(
    message: Entry.Message,
    collie: Collie,
    modifier: Modifier,
    streaming: Boolean,
    turn: TurnSummary?,
) {
    when (message.role) {
        Role.User ->
            Box(modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
                Surface(
                    color = MaterialTheme.colorScheme.primaryContainer,
                    shape = RoundedCornerShape(16.dp, 16.dp, 4.dp, 16.dp),
                    modifier = Modifier.widthIn(max = 320.dp),
                ) {
                    Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Blocks(message.blocks, collie)
                    }
                }
            }
        Role.Agent ->
            Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Blocks(message.blocks, collie, streaming)
                // Once the reply is whole: when its turn ended, what it edited, and a quiet way to copy it as written.
                val text = remember(message.blocks) { replyText(message.blocks) }
                AnimatedVisibility(!streaming && text.isNotBlank(), enter = fadeIn(), exit = fadeOut()) {
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 28.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Box(Modifier.weight(1f)) { turn?.let { Summary(it) } }
                        Box(Modifier.offset(x = 10.dp)) { CopyButton(text, "reply") }
                    }
                }
            }
        Role.Session ->
            Surface(
                color = MaterialTheme.colorScheme.secondaryContainer,
                shape = RoundedCornerShape(12.dp),
                modifier = modifier.fillMaxWidth(),
            ) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        stringResource(R.string.entry_from_session, message.from ?: "?"),
                        style = MaterialTheme.typography.labelMedium,
                    )
                    Blocks(message.blocks, collie)
                }
            }
    }
}

/** "17:16 · 12 s · Edited 2 files +18 −4": when the turn ended, how long it ran, and what its agent's own edit tools changed. */
@Composable
private fun Summary(turn: TurnSummary) {
    val colors = Tokens.colors
    val context = LocalContext.current
    val ended = remember(turn.at) { endedAt(context, turn.at) }
    val took = turn.elapsedMs?.let { elapsed(it) }
    val edited = turn.edits?.let { pluralStringResource(R.plurals.reply_edited, it.files, it.files) }
    // The words in the body's face, which has every script; the counts in mono, as diffs are.
    val mono = SpanStyle(fontFamily = JetBrainsMono, fontSize = 12.sp)
    Text(
        buildAnnotatedString {
            append(ended)
            took?.let { append(" · $it") }
            val edits = turn.edits
            if (edits != null && edited != null) {
                append(" · $edited")
                if (edits.added > 0) withStyle(mono.copy(color = colors.added)) { append(" +${edits.added}") }
                if (edits.removed >
                    0
                ) {
                    withStyle(mono.copy(color = colors.removed)) { append(" \u2212${edits.removed}") }
                }
            }
        },
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
}

/** The time a turn ended in the user's format, with the date unless it was today. */
private fun endedAt(
    context: Context,
    at: Long,
): String {
    val flags =
        DateUtils.FORMAT_SHOW_TIME or
            if (DateUtils.isToday(at)) 0 else DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH
    return DateUtils.formatDateTime(context, at, flags)
}

/** How long a turn ran: seconds under a minute, minutes and seconds under an hour, then hours and minutes. */
@Composable
private fun elapsed(ms: Long): String {
    val s = (ms + 500) / 1000
    return when {
        s < 60 -> stringResource(R.string.elapsed_s, s.coerceAtLeast(1))
        s < 3600 -> stringResource(R.string.elapsed_ms, s / 60, s % 60)
        else -> stringResource(R.string.elapsed_hm, s / 3600, s / 60 % 60)
    }
}

/** What a reply says, as its agent wrote it: its text blocks' Markdown, in order. */
internal fun replyText(blocks: List<Block>): String =
    blocks.filterIsInstance<Block.Text>().joinToString("\n\n") { it.text.trim('\n') }

@Composable
internal fun Blocks(
    blocks: List<Block>,
    collie: Collie,
    streaming: Boolean = false,
) {
    for (block in blocks) BlockView(block, collie, streaming)
}

@Composable
private fun BlockView(
    block: Block,
    collie: Collie,
    streaming: Boolean,
) {
    when (block) {
        is Block.Text -> Markdown(block.text, selectable = !streaming)
        is Block.Thinking ->
            Foldable(stringResource(R.string.entry_thinking), Icons.drawable.ic_brain, Modifier) {
                Text(
                    block.text,
                    style = MaterialTheme.typography.bodySmall.copy(fontStyle = FontStyle.Italic),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        is Block.Image -> BlobImage(block.ref, collie)
        is Block.Audio ->
            Quiet(
                stringResource(R.string.entry_audio, block.mime, size(block.ref.size)),
                Icons.drawable.ic_paperclip,
                Modifier,
            )
        is Block.Link -> {
            // A file of the host opens in the viewer; anything else is a link, never fetched unasked.
            val open = LocalOpenFile.current
            val path = pathOfFileUri(block.uri)
            if (open != null && path != null) {
                Quiet(
                    block.name,
                    Icons.drawable.ic_file_text,
                    Modifier.clickable { open(FileSource.Absolute(path), null) },
                )
            } else {
                Text(link(block.name, block.uri), style = MaterialTheme.typography.bodyMedium)
            }
        }
        is Block.Resource -> {
            val open = LocalOpenFile.current
            Foldable(block.name, Icons.drawable.ic_paperclip, Modifier) {
                when {
                    block.text != null -> {
                        CodeBlock(block.text.orEmpty())
                        if (open != null) {
                            // The copy that went with the prompt, beside the file as it is now.
                            TextButton(onClick = {
                                val current = pathOfFileUri(block.uri)?.let { FileSource.Absolute(it) }
                                open(collie.capture(Captured(block.name, block.text.orEmpty(), current)), null)
                            }) { Text(stringResource(R.string.viewer_open)) }
                        }
                    }
                    block.ref != null -> Quiet(size(block.ref?.size ?: 0), Icons.drawable.ic_paperclip, Modifier)
                }
            }
        }
        is Block.Skill -> Quiet("/${block.name}", Icons.drawable.ic_wrench, Modifier)
    }
}

@Composable
private fun link(
    name: String,
    uri: String,
): AnnotatedString {
    val color = MaterialTheme.colorScheme.primary
    return buildAnnotatedString {
        withLink(
            LinkAnnotation.Url(
                uri,
                TextLinkStyles(SpanStyle(color = color, textDecoration = TextDecoration.Underline)),
            ),
        ) {
            append(name)
        }
    }
}

private fun size(bytes: Long): String =
    when {
        bytes >= 1 shl 20 -> "%.1f MiB".format(bytes / 1048576.0)
        bytes >= 1 shl 10 -> "%.1f KiB".format(bytes / 1024.0)
        else -> "$bytes B"
    }

/** The long side of a decoded image at most, in pixels. */
private const val IMAGE_MAX = 2048

/** [width] × [height] scaled down to fit [limit] on its long side; null when it fits already. */
internal fun fitWithin(
    width: Int,
    height: Int,
    limit: Int,
): Pair<Int, Int>? {
    val long = maxOf(width, height)
    if (long <= limit || limit <= 0) return null
    val scale = limit.toDouble() / long
    return maxOf(1, (width * scale).roundToInt()) to maxOf(1, (height * scale).roundToInt())
}

/** An image pulled from its host once, then from the core's cache. */
@Composable
private fun BlobImage(
    ref: BlobRef,
    collie: Collie,
) {
    // Decoded no larger than the screen can show: a phone photo at full size
    // would be 48 MB of pixels for every one in the timeline.
    val limit = minOf(IMAGE_MAX, 2 * LocalWindowInfo.current.containerSize.width)
    val image by produceState<Got<ImageBitmap>?>(null, ref) {
        value =
            when (val bytes = collie.blob(ref)) {
                is Got.Ok ->
                    withContext(Dispatchers.Default) {
                        try {
                            val source = ImageDecoder.createSource(ByteBuffer.wrap(bytes.value))
                            val bitmap =
                                ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
                                    fitWithin(info.size.width, info.size.height, limit)?.let { (w, h) ->
                                        decoder.setTargetSize(w, h)
                                    }
                                }
                            Got.Ok(bitmap.asImageBitmap())
                        } catch (e: IOException) {
                            Got.Failed(e.message ?: "not an image")
                        }
                    }
                is Got.Failed -> bytes
            }
    }
    when (val shown = image) {
        null -> Quiet(stringResource(R.string.entry_image_loading, size(ref.size)), Icons.drawable.ic_image, Modifier)
        is Got.Failed ->
            Quiet(
                stringResource(R.string.entry_image_failed, shown.why),
                Icons.drawable.ic_image,
                Modifier,
            )
        is Got.Ok ->
            Image(
                shown.value,
                null,
                contentScale = ContentScale.Fit,
                modifier = Modifier.heightIn(max = 320.dp).clip(RoundedCornerShape(8.dp)),
            )
    }
}

@Composable
private fun Attachment(
    ref: BlobRef,
    mime: String,
    collie: Collie,
    modifier: Modifier,
) {
    if (mime.startsWith("image/")) {
        Box(modifier) { BlobImage(ref, collie) }
    } else {
        Quiet(stringResource(R.string.entry_attachment, mime, size(ref.size)), Icons.drawable.ic_paperclip, modifier)
    }
}

@Composable
private fun ToolCall(
    call: Entry.ToolCall,
    collie: Collie,
    terminals: Map<String, Entry.Command>,
    modifier: Modifier,
) {
    // The terminals it ran stay in sight under it; the rest folds away.
    val ran = call.output.mapNotNull { (it as? ToolOutput.Terminal)?.let { t -> terminals[t.id] } }
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (call.finished) ToolCard(call, collie, terminals) else LiveTool(call, collie, terminals)
        for (command in ran) Command(command, Modifier, echo = command.command?.trim() != call.title.trim())
    }
}

/** A tool call still under way: one line, its dot breathing while it runs. */
@Composable
private fun LiveTool(
    call: Entry.ToolCall,
    collie: Collie,
    terminals: Map<String, Entry.Command>,
) {
    val running = call.status == "in_progress"
    val said = stringResource(if (running) R.string.tool_running else R.string.tool_pending)
    var open by rememberSaveable { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .clickable { open = !open }
                .padding(vertical = 6.dp)
                .semantics(mergeDescendants = true) { stateDescription = said },
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(Modifier.size(16.dp), contentAlignment = Alignment.Center) {
                if (running) {
                    BreathingDot(MaterialTheme.colorScheme.tertiary)
                } else {
                    Icon(
                        painterResource(Icons.drawable.ic_circle),
                        null,
                        Modifier.size(12.dp),
                        tint = Tokens.colors.idle,
                    )
                }
            }
            Spacer(Modifier.width(8.dp))
            Shimmer(running, Modifier.weight(1f, fill = false)) {
                Text(
                    call.title,
                    style = MaterialTheme.typography.bodyMedium,
                    fontFamily = if (call.kind == "execute") JetBrainsMono else null,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = if (open) Int.MAX_VALUE else 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(Modifier.width(4.dp))
            Chevron(open)
        }
        Unfold(open) {
            Column(Modifier.padding(start = 24.dp, bottom = 4.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                ToolBody(call, collie, terminals)
            }
        }
    }
}

/** A chevron that turns down as what it heads opens. */
@Composable
private fun Chevron(open: Boolean) {
    val turn by animateFloatAsState(if (open) 90f else 0f, CollieMotion.SnappyFloat, label = "chevron")
    Icon(
        painterResource(Icons.drawable.ic_chevron_right),
        null,
        Modifier.size(16.dp).graphicsLayer { rotationZ = turn },
        tint = MaterialTheme.colorScheme.outline,
    )
}

/** A body that opens below its heading, the one height animation on its level. */
@Composable
private fun Unfold(
    open: Boolean,
    content: @Composable () -> Unit,
) {
    AnimatedVisibility(
        visible = open,
        enter = expandVertically(CollieMotion.StandardSize) + fadeIn(tween(CollieMotion.FADE_STANDARD_MS)),
        exit = shrinkVertically(CollieMotion.StandardSize) + fadeOut(tween(CollieMotion.FADE_FAST_MS)),
    ) { content() }
}

/** Finished tool calls as one line that says what they did; open, each call. */
@Composable
private fun Run(
    run: Shown.Run,
    collie: Collie,
    terminals: Map<String, Entry.Command>,
    modifier: Modifier,
) {
    var open by rememberSaveable { mutableStateOf(false) }
    val calls = remember(run) { run.calls }
    val failed = calls.count { it.status == "failed" }
    val kinds = calls.map { it.kind }.distinct()
    val summary = runSummary(calls)
    Column(modifier.fillMaxWidth()) {
        Row(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .clickable { open = !open }
                .padding(vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                painterResource(kinds.singleOrNull()?.let(::kindIcon) ?: Icons.drawable.ic_wrench),
                null,
                Modifier.size(16.dp),
                tint = MaterialTheme.colorScheme.outline,
            )
            Spacer(Modifier.width(8.dp))
            Text(
                summary,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            Spacer(Modifier.width(6.dp))
            if (failed == 0) {
                Icon(
                    painterResource(Icons.drawable.ic_check),
                    stringResource(R.string.tool_done),
                    Modifier.size(14.dp),
                    tint = Tokens.colors.live,
                )
            } else {
                Text(
                    pluralStringResource(R.plurals.run_failed, failed, failed),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.error,
                    maxLines = 1,
                )
            }
            Spacer(Modifier.width(4.dp))
            Chevron(open)
        }
        Unfold(open) {
            Column(Modifier.padding(top = 4.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                for (row in run.rows) {
                    key(
                        row.key,
                    ) { ToolCall(row.entry as Entry.ToolCall, collie, terminals, Modifier) }
                }
            }
        }
    }
}

/** The file a tool call worked on, by its name alone. */
private fun Entry.ToolCall.file(): String? {
    locations.firstOrNull()?.let { return it.name.ifEmpty { null } }
    val path = output.firstNotNullOfOrNull { (it as? ToolOutput.Diff)?.files?.firstOrNull() } ?: return null
    return path
        .substringAfterLast('/')
        .substringAfterLast('\\')
        .ifEmpty { null }
}

/** "Read 2 files · edited link.rs +4 −2 · ran cargo test", kinds in the order they came. */
@Composable
private fun runSummary(calls: List<Entry.ToolCall>): AnnotatedString {
    val colors = Tokens.colors
    val resources = LocalResources.current
    return remember(calls, colors, resources) { runSummary(calls, colors, resources) }
}

private fun runSummary(
    calls: List<Entry.ToolCall>,
    colors: CollieColors,
    resources: Resources,
): AnnotatedString {
    val groups = calls.groupBy { if (it.kind in SUMMED) it.kind else "other" }
    val parts =
        groups.map { (kind, group) ->
            val one = group.singleOrNull()
            val n = group.size

            fun many(id: Int) = resources.getQuantityString(id, n, n)
            when (kind) {
                "read" ->
                    one?.file()?.let { resources.getString(R.string.run_read_one, it) }
                        ?: many(R.plurals.run_read)
                "edit" ->
                    one?.file()?.let { resources.getString(R.string.run_edit_one, it) }
                        ?: many(R.plurals.run_edit)
                "execute" ->
                    one?.let { resources.getString(R.string.run_execute_one, it.title) }
                        ?: many(R.plurals.run_execute)
                "search" -> one?.title ?: many(R.plurals.run_search)
                "fetch" -> one?.title ?: many(R.plurals.run_fetch)
                else -> one?.title ?: many(R.plurals.run_other)
            } to kind
        }
    val edits =
        groups["edit"]
            ?.flatMap { it.output }
            ?.filterIsInstance<ToolOutput.Diff>()
            ?.mapNotNull { it.patch }
            ?.map(::patchSize)
            ?.reduceOrNull { a, b -> (a.first + b.first) to (a.second + b.second) }
    return buildAnnotatedString {
        // A sentence: capital at its start only. Titles an agent wrote stay as written.
        parts.forEachIndexed { index, (text, kind) ->
            if (index > 0) append(" · ")
            val phrase = kind in SUMMED && kind != "search" && kind != "fetch" || groups.getValue(kind).size > 1
            append(
                when {
                    index == 0 -> text.replaceFirstChar { it.titlecase() }
                    phrase -> text.replaceFirstChar { it.lowercase() }
                    else -> text
                },
            )
            if (kind == "edit" && edits != null) {
                append(" ")
                withStyle(SpanStyle(color = colors.added)) { append("+${edits.first}") }
                append(" ")
                withStyle(SpanStyle(color = colors.removed)) { append("−${edits.second}") }
            }
        }
    }
}

/** Kinds a run names on their own; the rest are counted together. */
private val SUMMED = setOf("read", "edit", "execute", "search", "fetch")

/** The icon for what a tool call does (ACP's `kind`). */
private fun kindIcon(kind: String) =
    when (kind) {
        "read" -> Icons.drawable.ic_file_text
        "edit" -> Icons.drawable.ic_file_diff
        "delete" -> Icons.drawable.ic_trash
        "move" -> Icons.drawable.ic_folder
        "search" -> Icons.drawable.ic_search
        "execute" -> Icons.drawable.ic_square_terminal
        "think" -> Icons.drawable.ic_brain
        "fetch" -> Icons.drawable.ic_globe
        else -> Icons.drawable.ic_wrench
    }

/** Lines added and removed by a git patch. */
internal fun patchSize(patch: String): Pair<Int, Int> {
    var added = 0
    var removed = 0
    for (line in patch.lineSequence()) {
        when {
            line.startsWith("+++") || line.startsWith("---") -> {}
            line.startsWith("+") -> added++
            line.startsWith("-") -> removed++
        }
    }
    return added to removed
}

@Composable
private fun ToolCard(
    call: Entry.ToolCall,
    collie: Collie,
    terminals: Map<String, Entry.Command>,
) {
    val colors = Tokens.colors
    val size =
        call.output
            .filterIsInstance<ToolOutput.Diff>()
            .mapNotNull { it.patch }
            .map(::patchSize)
            .reduceOrNull { a, b -> (a.first + b.first) to (a.second + b.second) }
    Foldable(
        call.title,
        kindIcon(call.kind),
        Modifier,
        titleFont = if (call.kind == "execute") JetBrainsMono else null,
        trailing = {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                size?.let { (added, removed) ->
                    Text(
                        buildAnnotatedString {
                            withStyle(SpanStyle(color = colors.added)) { append("+$added") }
                            append(" ")
                            withStyle(SpanStyle(color = colors.removed)) { append("−$removed") }
                        },
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = JetBrainsMono,
                    )
                }
                if (call.status == "failed") {
                    Icon(
                        painterResource(Icons.drawable.ic_x),
                        stringResource(R.string.tool_failed),
                        Modifier.size(16.dp),
                        tint = colors.dead,
                    )
                }
            }
        },
    ) { ToolBody(call, collie, terminals) }
}

/** What a tool call took and gave. */
@Composable
private fun ToolBody(
    call: Entry.ToolCall,
    collie: Collie,
    terminals: Map<String, Entry.Command>,
) {
    if (call.locations.isNotEmpty()) {
        // Each place opens in the viewer at its line.
        val open = LocalOpenFile.current
        Column {
            for (location in call.locations) {
                Text(
                    location.shown,
                    style = CodeStyle,
                    color =
                        if (open !=
                            null
                        ) {
                            MaterialTheme.colorScheme.primary
                        } else {
                            MaterialTheme.colorScheme.onSurfaceVariant
                        },
                    modifier =
                        if (open != null) {
                            Modifier
                                .clickable {
                                    open(
                                        FileSource.Absolute(location.path),
                                        location.line,
                                    )
                                }.padding(vertical = 2.dp)
                        } else {
                            Modifier
                        },
                )
            }
        }
    }
    call.input?.let { CodeBlock(it, language = stringResource(R.string.tool_input)) }
    for (output in call.output) {
        when (output) {
            is ToolOutput.Content -> BlockView(output.block, collie, streaming = false)
            is ToolOutput.Diff -> Diff(output.files, output.patch)
            is ToolOutput.Terminal ->
                if (output.id !in terminals) {
                    Quiet(
                        stringResource(R.string.tool_terminal, output.id),
                        Icons.drawable.ic_square_terminal,
                        Modifier,
                    )
                }
            is ToolOutput.Session ->
                Quiet(
                    stringResource(R.string.tool_session, output.id),
                    Icons.drawable.ic_bot,
                    Modifier,
                )
        }
    }
}

/** How many lines of a patch show until it is opened. */
private const val DIFF_LINES = 40

/** The lines of [patch] to show: all of them when [whole], else the first [DIFF_LINES]; and how many are left out. */
internal fun diffShown(
    patch: String,
    whole: Boolean,
): Pair<List<String>, Int> {
    val lines = patch.trimEnd('\n').lines()
    return if (whole || lines.size <= DIFF_LINES) lines to 0 else lines.take(DIFF_LINES) to lines.size - DIFF_LINES
}

/**
 * The files a tool changed, and its patch: one text, coloured by line, the first [DIFF_LINES]
 * lines until tapped open; the header copies the whole patch.
 */
@Composable
private fun Diff(
    files: List<String>,
    patch: String?,
) {
    val colors = Tokens.colors
    val scheme = MaterialTheme.colorScheme
    var whole by rememberSaveable { mutableStateOf(false) }
    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(colors.codeBackground)
            .animateContentSize(),
    ) {
        DisableSelection {
            Row(
                Modifier.fillMaxWidth().background(scheme.onSurface.copy(alpha = 0.04f)).padding(start = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    files.joinToString("\n"),
                    style = MaterialTheme.typography.labelSmall,
                    color = scheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f).padding(vertical = 8.dp),
                )
                if (patch != null) CopyButton(patch, files.firstOrNull() ?: "patch")
            }
        }
        if (patch == null) return@Column
        val (lines, hidden) = remember(patch, whole) { diffShown(patch, whole) }
        val text = remember(lines, colors, scheme) { patchText(lines, colors, scheme) }
        Text(
            text,
            style = CodeStyle,
            softWrap = false,
            modifier = Modifier.horizontalScroll(rememberScrollState()).padding(10.dp),
        )
        if (hidden > 0 || whole) {
            DisableSelection {
                Text(
                    if (whole) {
                        stringResource(R.string.diff_fewer)
                    } else {
                        pluralStringResource(R.plurals.diff_more, hidden, hidden)
                    },
                    style = MaterialTheme.typography.labelMedium,
                    color = scheme.primary,
                    modifier =
                        Modifier
                            .fillMaxWidth()
                            .clickable { whole = !whole }
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                )
            }
        }
    }
}

@Composable
private fun Plan(
    plan: Entry.Plan,
    modifier: Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = RoundedCornerShape(12.dp),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(painterResource(Icons.drawable.ic_list_checks), null, Modifier.size(16.dp))
                Spacer(Modifier.width(8.dp))
                Text(stringResource(R.string.entry_plan), style = MaterialTheme.typography.labelLarge)
            }
            plan.markdown?.let { Markdown(it) }
            for (item in plan.items) {
                val done = item.status == "completed"
                val (icon, tint) =
                    when (item.status) {
                        "completed" -> Icons.drawable.ic_check to Tokens.colors.live
                        "in_progress" -> Icons.drawable.ic_circle_dot to MaterialTheme.colorScheme.tertiary
                        else -> Icons.drawable.ic_circle to MaterialTheme.colorScheme.outline
                    }
                Row(verticalAlignment = Alignment.Top) {
                    Icon(painterResource(icon), null, Modifier.padding(top = 2.dp).size(16.dp), tint = tint)
                    Spacer(Modifier.width(8.dp))
                    Text(
                        item.content,
                        style =
                            MaterialTheme.typography.bodyMedium.copy(
                                textDecoration = if (done) TextDecoration.LineThrough else null,
                            ),
                        color = if (done) MaterialTheme.colorScheme.onSurfaceVariant else Color.Unspecified,
                    )
                }
            }
        }
    }
}

@Composable
private fun Command(
    command: Entry.Command,
    modifier: Modifier,
    echo: Boolean = true,
) {
    var whole by rememberSaveable { mutableStateOf(false) }
    val lines = command.output.trimEnd().lines()
    val shown = if (whole || lines.size <= TAIL_LINES) lines else lines.takeLast(TAIL_LINES)
    Column(modifier.fillMaxWidth().animateContentSize(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        CodeBlock(
            buildString {
                if (echo) {
                    command.cwd?.let { appendLine(it) }
                    command.command?.let { appendLine("$ $it") }
                }
                if (shown.size < lines.size) appendLine("…")
                append(shown.joinToString("\n"))
                if (command.truncated) append("\n…")
            },
            modifier = Modifier.clickable(enabled = lines.size > TAIL_LINES) { whole = !whole },
        )
        command.exit?.let {
            Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

@Composable
private fun Notice(
    notice: Entry.Notice,
    modifier: Modifier,
) {
    val color =
        when (notice.severity) {
            "error" -> MaterialTheme.colorScheme.error
            "warning" -> Tokens.colors.warning
            else -> MaterialTheme.colorScheme.onSurfaceVariant
        }
    Column(modifier.fillMaxWidth()) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Icon(painterResource(Icons.drawable.ic_triangle_alert), null, Modifier.size(14.dp), tint = color)
            Spacer(Modifier.width(6.dp))
            Text(notice.title, style = MaterialTheme.typography.labelLarge, color = color)
        }
        notice.description?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
    }
}

/** A one-line aside. */
@Composable
private fun Quiet(
    text: String,
    icon: Int,
    modifier: Modifier,
) {
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        Icon(painterResource(icon), null, Modifier.size(14.dp), tint = MaterialTheme.colorScheme.outline)
        Spacer(Modifier.width(6.dp))
        Text(text, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

/** A titled row whose body opens on tap. */
@Composable
private fun Foldable(
    title: String,
    icon: Int,
    modifier: Modifier,
    titleFont: FontFamily? = null,
    trailing: (@Composable () -> Unit)? = null,
    body: @Composable () -> Unit,
) {
    // Per entry, not per title: an agent renaming a tool call mid-turn must
    // not shut what the user opened.
    var open by rememberSaveable { mutableStateOf(false) }
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = RoundedCornerShape(10.dp),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clickable { open = !open }
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    painterResource(icon),
                    null,
                    Modifier.size(16.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    title,
                    style = MaterialTheme.typography.bodyMedium,
                    fontFamily = titleFont,
                    maxLines = if (open) Int.MAX_VALUE else 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                trailing?.let {
                    Spacer(Modifier.width(8.dp))
                    it()
                }
                Chevron(open)
            }
            Unfold(open) {
                Column(
                    Modifier.padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    body()
                }
            }
        }
    }
}

/** Names devices: this one, the hosts by their labels. */
@Immutable
internal data class Devices(
    val me: String?,
    val labels: Map<String, String>,
)

@Composable
private fun Decided(
    asked: Entry.Asked?,
    decided: Entry.Decided,
    devices: Devices,
    modifier: Modifier,
) {
    val choice = decided.choice
    if (choice == null) {
        Quiet(stringResource(R.string.entry_withdrawn), Icons.drawable.ic_triangle_alert, modifier)
        return
    }
    val rejected = decided.kind == ChoiceKind.RejectOnce || decided.kind == ChoiceKind.RejectAlways
    val what =
        stringResource(
            when (decided.kind) {
                ChoiceKind.AllowOnce, ChoiceKind.AllowAlways -> R.string.entry_allowed
                ChoiceKind.RejectOnce, ChoiceKind.RejectAlways -> R.string.entry_rejected
                ChoiceKind.Other, null -> R.string.entry_chose
            },
            choice,
        )
    val by =
        decided.byDevice?.let {
            when (it) {
                devices.me -> stringResource(R.string.entry_by_me)
                else -> devices.labels[it] ?: stringResource(R.string.entry_by_other)
            }
        }
    Quiet(
        listOfNotNull(asked?.title, what, by).joinToString(" · "),
        if (rejected) Icons.drawable.ic_x else Icons.drawable.ic_check,
        modifier,
    )
}
