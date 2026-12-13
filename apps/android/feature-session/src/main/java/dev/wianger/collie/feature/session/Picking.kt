package dev.wianger.collie.feature.session

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.OutputTransformation
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.delete
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.wianger.collie.core.Draft
import dev.wianger.collie.core.Mention
import dev.wianger.collie.ui.CollieMotion
import kotlinx.coroutines.delay
import dev.wianger.collie.ui.R as Icons

/** How long a query waits before the picker says it is looking. */
private const val QUIET_MS = 120L

/**
 * The composer's draft: its text and the mentions within it, which move
 * as it is edited, go whole at their edge (calling [onSwallow]) and turn
 * back into text when edited inside.
 */
@Stable
internal class DraftState(
    private val onSwallow: () -> Unit,
) {
    val editor = TextFieldState()

    var mentions by mutableStateOf(emptyList<Mention>())
        private set

    val input =
        InputTransformation {
            val edits =
                List(changes.changeCount) { i ->
                    val from = changes.getOriginalRange(i)
                    val to = changes.getRange(i)
                    Change(from.start, from.end, to.start, to.end)
                }
            val tracked = track(mentions, edits, originalText, asCharSequence())
            tracked.swallow?.let { (start, end) ->
                delete(start, end)
                onSwallow()
            }
            mentions = tracked.mentions
        }

    val draft: Draft get() = Draft(editor.text.toString(), mentions)

    /** The `@` query at the cursor, while one is typed. */
    val query: Query?
        get() {
            val selection = editor.selection
            return if (selection.collapsed) query(editor.text, selection.start, mentions) else null
        }

    fun set(draft: Draft) {
        editor.setTextAndPlaceCursorAtEnd(draft.text)
        mentions = draft.mentions
    }

    fun clear() {
        editor.clearText()
        mentions = emptyList()
    }

    /** The query typed becomes a mention of [hit]. */
    fun pick(
        query: Query,
        hit: PickHit,
    ) {
        val before = draft
        val (after, cursor) = pick(before, query, hit.file, hit.shown)
        val inserted = after.text.length - before.text.length + (query.end - query.at)
        editor.edit {
            replace(query.at, query.end, after.text.substring(query.at, query.at + inserted))
            selection = TextRange(cursor)
        }
        mentions = after.mentions
    }

    /** Draws each mention as a tinted range behind its plain text. */
    fun tint(
        background: Color,
        text: Color,
    ) = OutputTransformation {
        for (m in mentions) {
            if (m.end <= length) addStyle(SpanStyle(color = text, background = background), m.start, m.end)
        }
    }
}

/**
 * Docked over the composer while an `@` query is typed: the files in play,
 * then the workspace's. The last list stays until the next arrives; a thin
 * line says the host is looking only once that takes a moment.
 */
@Composable
internal fun FilePicker(
    picker: Picker?,
    onPreview: ((PickHit) -> Unit)?,
    onPick: (PickHit) -> Unit,
) {
    var last by remember { mutableStateOf(picker) }
    if (picker != null) last = picker
    AnimatedVisibility(
        visible = picker != null,
        enter = expandVertically(CollieMotion.StandardSize) + fadeIn(),
        exit = shrinkVertically(CollieMotion.StandardSize) + fadeOut(),
    ) {
        val shown = last ?: return@AnimatedVisibility
        Column {
            var slow by remember { mutableStateOf(false) }
            LaunchedEffect(shown.waiting, shown.query) {
                slow = false
                if (shown.waiting) {
                    delay(QUIET_MS)
                    slow = true
                }
            }
            Box(Modifier.fillMaxWidth().height(2.dp)) {
                if (slow) LinearProgressIndicator(Modifier.fillMaxWidth().height(2.dp))
            }
            LazyColumn(Modifier.fillMaxWidth().heightIn(max = 264.dp)) {
                if (shown.inPlay.isNotEmpty()) {
                    item(key = "in-play") { Heading(stringResource(R.string.picker_in_session)) }
                    items(shown.inPlay, key = { "p" + it.key }) { FileRow(it, onPreview, onPick) }
                    if (shown.hits.isNotEmpty()) item(key = "files") { Heading(stringResource(R.string.picker_files)) }
                }
                items(shown.hits, key = { "h" + it.key }) { FileRow(it, onPreview, onPick) }
                if (shown.inPlay.isEmpty() && shown.hits.isEmpty() && !shown.waiting) {
                    item(key = "none") { Note(stringResource(R.string.picker_none)) }
                }
                if (!shown.complete) item(key = "partial") { Note(stringResource(R.string.picker_partial)) }
            }
        }
    }
}

@Composable
private fun Heading(text: String) =
    Text(
        text,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 10.dp, bottom = 2.dp),
    )

@Composable
private fun Note(text: String) =
    Text(
        text,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(horizontal = 16.dp, vertical = 12.dp),
    )

/** A file: its kind, its name with the matched letters tinted, its folder start-ellipsised. */
@Composable
private fun FileRow(
    hit: PickHit,
    onPreview: ((PickHit) -> Unit)?,
    onPick: (PickHit) -> Unit,
) {
    val cut = hit.path.trimEnd('/').let { p -> maxOf(p.lastIndexOf('/'), p.lastIndexOf('\\')) + 1 }
    val name = hit.path.substring(cut)
    val parent = hit.path.substring(0, cut).trimEnd('/', '\\')
    val tint = MaterialTheme.colorScheme.primary
    Row(
        Modifier
            .fillMaxWidth()
            .clickable { onPick(hit) }
            .heightIn(min = 48.dp)
            .padding(horizontal = 16.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(
            painterResource(if (hit.dir) Icons.drawable.ic_folder else Icons.drawable.ic_file_text),
            null,
            Modifier.size(18.dp),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Column(Modifier.weight(1f)) {
            Text(
                matched(name, hit.matched.map { it - cut }, tint),
                style = MaterialTheme.typography.bodyMedium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (parent.isNotEmpty()) {
                Text(
                    matched(parent, hit.matched, tint),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.StartEllipsis,
                )
            }
        }
        // A file looked at before it is picked; a folder has nothing to show.
        if (onPreview != null && !hit.dir) {
            IconButton(onClick = { onPreview(hit) }, Modifier.size(36.dp)) {
                Icon(
                    painterResource(Icons.drawable.ic_eye),
                    stringResource(R.string.picker_preview),
                    Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

/** [text] with the characters at [positions] in [tint], bold. */
private fun matched(
    text: String,
    positions: List<Int>,
    tint: Color,
): AnnotatedString {
    val at = positions.filter { it in text.indices }.toSet()
    return buildAnnotatedString {
        text.forEachIndexed { i, c ->
            if (i in
                at
            ) {
                withStyle(SpanStyle(color = tint, fontWeight = FontWeight.SemiBold)) { append(c) }
            } else {
                append(c)
            }
        }
    }
}
