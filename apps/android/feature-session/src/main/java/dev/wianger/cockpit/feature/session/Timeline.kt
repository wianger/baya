package dev.wianger.cockpit.feature.session

import android.graphics.BitmapFactory
import androidx.compose.animation.animateContentSize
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.unit.dp
import dev.wianger.cockpit.core.BlobRef
import dev.wianger.cockpit.core.Block
import dev.wianger.cockpit.core.ChoiceKind
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Entry
import dev.wianger.cockpit.core.Got
import dev.wianger.cockpit.core.Role
import dev.wianger.cockpit.core.ToolOutput
import dev.wianger.cockpit.ui.CodeBlock
import dev.wianger.cockpit.ui.CodeStyle
import dev.wianger.cockpit.ui.Markdown
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import dev.wianger.cockpit.ui.Cockpit as Tokens
import dev.wianger.cockpit.ui.R as Icons

/** Lines of command output shown before the rest is asked for. */
private const val TAIL_LINES = 12

@Composable
internal fun TimelineEntry(
    entry: Entry,
    cockpit: Cockpit,
    terminals: Map<String, Entry.Command>,
    devices: Devices,
    modifier: Modifier = Modifier,
) {
    when (entry) {
        is Entry.Message -> Message(entry, cockpit, modifier)
        is Entry.ToolCall -> ToolCall(entry, cockpit, terminals, modifier)
        is Entry.Plan -> Plan(entry, modifier)
        is Entry.Command -> Command(entry, modifier)
        is Entry.Compaction ->
            Foldable(
                stringResource(R.string.entry_compaction, entry.status),
                Icons.drawable.ic_list_checks,
                modifier,
            ) {
                Blocks(entry.summary, cockpit)
                entry.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            }
        is Entry.Asked ->
            Quiet(stringResource(R.string.entry_asked, entry.title), Icons.drawable.ic_triangle_alert, modifier)
        is Entry.Decided -> Decided(entry, devices, modifier)
        is Entry.Subagent ->
            Foldable(entry.title ?: stringResource(R.string.entry_subagent), Icons.drawable.ic_bot, modifier) {
                entry.description?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
                entry.activity?.let { Text(it, style = MaterialTheme.typography.labelSmall) }
            }
        is Entry.Notice -> Notice(entry, modifier)
        is Entry.Attachment -> Attachment(entry.ref, entry.mime, cockpit, modifier)
    }
}

@Composable
private fun Message(
    message: Entry.Message,
    cockpit: Cockpit,
    modifier: Modifier,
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
                        Blocks(message.blocks, cockpit)
                    }
                }
            }
        Role.Agent ->
            Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Blocks(message.blocks, cockpit)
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
                    Blocks(message.blocks, cockpit)
                }
            }
    }
}

@Composable
internal fun Blocks(
    blocks: List<Block>,
    cockpit: Cockpit,
) {
    for (block in blocks) BlockView(block, cockpit)
}

@Composable
private fun BlockView(
    block: Block,
    cockpit: Cockpit,
) {
    when (block) {
        is Block.Text -> Markdown(block.text)
        is Block.Thinking ->
            Foldable(stringResource(R.string.entry_thinking), Icons.drawable.ic_brain, Modifier) {
                Text(
                    block.text,
                    style = MaterialTheme.typography.bodySmall.copy(fontStyle = FontStyle.Italic),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        is Block.Image -> BlobImage(block.ref, cockpit)
        is Block.Audio ->
            Quiet(
                stringResource(R.string.entry_audio, block.mime, size(block.ref.size)),
                Icons.drawable.ic_paperclip,
                Modifier,
            )
        is Block.Link -> Text(link(block.name, block.uri), style = MaterialTheme.typography.bodyMedium)
        is Block.Resource ->
            Foldable(block.uri, Icons.drawable.ic_paperclip, Modifier) {
                when {
                    block.text != null -> CodeBlock(block.text.orEmpty())
                    block.ref != null -> Quiet(size(block.ref?.size ?: 0), Icons.drawable.ic_paperclip, Modifier)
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

/** An image pulled from its host once, then from the core's cache. */
@Composable
private fun BlobImage(
    ref: BlobRef,
    cockpit: Cockpit,
) {
    val image by produceState<Got<ImageBitmap>?>(null, ref) {
        value =
            when (val bytes = cockpit.blob(ref)) {
                is Got.Ok ->
                    withContext(Dispatchers.Default) {
                        BitmapFactory.decodeByteArray(bytes.value, 0, bytes.value.size)?.asImageBitmap()
                    }?.let { Got.Ok(it) } ?: Got.Failed("not an image")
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
    cockpit: Cockpit,
    modifier: Modifier,
) {
    if (mime.startsWith("image/")) {
        Box(modifier) { BlobImage(ref, cockpit) }
    } else {
        Quiet(stringResource(R.string.entry_attachment, mime, size(ref.size)), Icons.drawable.ic_paperclip, modifier)
    }
}

@Composable
private fun ToolCall(
    call: Entry.ToolCall,
    cockpit: Cockpit,
    terminals: Map<String, Entry.Command>,
    modifier: Modifier,
) {
    // The terminals it ran stay in sight under it; the rest folds away.
    val ran = call.output.mapNotNull { (it as? ToolOutput.Terminal)?.let { t -> terminals[t.id] } }
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        ToolCard(call, cockpit, terminals)
        for (command in ran) Command(command, Modifier, echo = command.command?.trim() != call.title.trim())
    }
}

@Composable
private fun ToolCard(
    call: Entry.ToolCall,
    cockpit: Cockpit,
    terminals: Map<String, Entry.Command>,
) {
    val colors = Tokens.colors
    val (tint, status) =
        when (call.status) {
            "completed" -> colors.live to stringResource(R.string.tool_done)
            "failed" -> colors.dead to stringResource(R.string.tool_failed)
            "in_progress" -> MaterialTheme.colorScheme.primary to stringResource(R.string.tool_running)
            "pending" -> colors.idle to stringResource(R.string.tool_pending)
            else -> colors.idle to call.status
        }
    Foldable(call.title, Icons.drawable.ic_wrench, Modifier, trailing = status, trailingColor = tint) {
        if (call.locations.isNotEmpty()) {
            Text(
                call.locations.joinToString("\n"),
                style = CodeStyle,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        call.input?.let { CodeBlock(it, stringResource(R.string.tool_input)) }
        for (output in call.output) {
            when (output) {
                is ToolOutput.Content -> BlockView(output.block, cockpit)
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
}

@Composable
private fun Diff(
    files: List<String>,
    patch: String?,
) {
    val colors = Tokens.colors
    Text(files.joinToString("\n"), style = CodeStyle)
    patch?.let { text ->
        Column(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(colors.codeBackground)
                .horizontalScroll(rememberScrollState())
                .padding(8.dp),
        ) {
            for (line in text.lines()) {
                Text(
                    line,
                    style = CodeStyle,
                    softWrap = false,
                    color =
                        when {
                            line.startsWith(
                                "+++",
                            ) ||
                                line.startsWith("---") -> MaterialTheme.colorScheme.onSurfaceVariant
                            line.startsWith("+") -> colors.added
                            line.startsWith("-") -> colors.removed
                            line.startsWith("@@") -> MaterialTheme.colorScheme.primary
                            else -> Color.Unspecified
                        },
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
                Text(
                    (
                        when (item.status) {
                            "completed" -> "☑ "
                            "in_progress" -> "▶ "
                            else -> "☐ "
                        }
                    ) + item.content,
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
    trailing: String? = null,
    trailingColor: Color = Color.Unspecified,
    body: @Composable () -> Unit,
) {
    var open by rememberSaveable(title) { mutableStateOf(false) }
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = RoundedCornerShape(10.dp),
        modifier = modifier.fillMaxWidth().animateContentSize(),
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
                    maxLines = if (open) Int.MAX_VALUE else 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                trailing?.let {
                    Spacer(Modifier.width(8.dp))
                    Text(it, style = MaterialTheme.typography.labelSmall, color = trailingColor)
                }
                Icon(
                    painterResource(if (open) Icons.drawable.ic_chevron_down else Icons.drawable.ic_chevron_right),
                    null,
                    Modifier.size(16.dp),
                    tint = MaterialTheme.colorScheme.outline,
                )
            }
            if (open) {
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
internal data class Devices(
    val me: String?,
    val labels: Map<String, String>,
)

@Composable
private fun Decided(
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
        by?.let { stringResource(R.string.entry_decided_by, what, it) } ?: what,
        if (rejected) Icons.drawable.ic_x else Icons.drawable.ic_check,
        modifier,
    )
}
