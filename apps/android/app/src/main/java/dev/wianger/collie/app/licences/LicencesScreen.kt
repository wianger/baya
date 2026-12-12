package dev.wianger.collie.app.licences

import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.SeekableTransitionState
import androidx.compose.animation.core.rememberTransition
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.wianger.collie.R
import dev.wianger.collie.app.backEnter
import dev.wianger.collie.app.backExit
import dev.wianger.collie.app.openEnter
import dev.wianger.collie.app.openExit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlin.coroutines.cancellation.CancellationException
import dev.wianger.collie.ui.R as Icons

/** Where the source of each release lives: its tag. */
private const val SOURCE = "https://github.com/wianger/baya/tree/collie-v"

/** A notice that is open: one of a section's, or the app's own licence (0) or notice (1). */
private data class Opened(
    val origin: Origin?,
    val index: Int,
) {
    fun saved() = "${origin?.name ?: "own"}:$index"

    companion object {
        fun of(saved: String?): Opened? =
            saved?.split(':')?.let { (origin, index) ->
                Opened(Origin.entries.firstOrNull { it.name == origin }, index.toInt())
            }
    }
}

/**
 * What the app ships and the terms of each: the app's own GPL-3.0 and its
 * source first, then the native libraries, Rust crates, Android libraries
 * and fonts and icons; any one opens to its full text.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun LicencesScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    val version =
        remember(context) {
            context.packageManager
                .getPackageInfo(context.packageName, 0)
                .versionName
                .orEmpty()
        }
    val licences by produceState<Licences?>(null, context) {
        value = withContext(Dispatchers.IO) { loadLicences(context.applicationContext) }
    }
    var saved by rememberSaveable { mutableStateOf<String?>(null) }
    val opened = Opened.of(saved)

    val shown =
        licences?.let { all ->
            opened?.let {
                when (it.origin) {
                    null ->
                        Notice(
                            "Collie",
                            version,
                            if (it.index == 0) "GPL-3.0" else null,
                            SOURCE + version,
                            listOf(all.own[it.index]),
                        )
                    else -> all.sections.getValue(it.origin).getOrNull(it.index)
                }
            }
        }
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        shown?.name ?: stringResource(R.string.licences_title),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                navigationIcon = {
                    IconButton(onClick = { if (opened != null) saved = null else onBack() }) {
                        Icon(painterResource(Icons.drawable.ic_arrow_left), stringResource(R.string.licences_back))
                    }
                },
            )
        },
    ) { padding ->
        val all = licences
        if (all == null) {
            Box(
                Modifier.fillMaxSize().padding(padding),
                contentAlignment = Alignment.Center,
            ) { CircularProgressIndicator() }
            return@Scaffold
        }
        // The list keeps its place while a text is open.
        val listState = rememberLazyListState()
        // A back gesture scrubs from the text to the list, and lets go to either.
        val seekable = remember { SeekableTransitionState(shown) }
        LaunchedEffect(shown) { seekable.animateTo(shown) }
        PredictiveBackHandler(enabled = opened != null) { gesture ->
            try {
                gesture.collect { seekable.seekTo(it.progress, targetState = null) }
                saved = null
            } catch (e: CancellationException) {
                seekable.animateTo(seekable.currentState)
                throw e
            }
        }
        rememberTransition(seekable, label = "licence").AnimatedContent(
            modifier = Modifier.padding(padding),
            transitionSpec = {
                if (targetState == null) {
                    // The text shrinks away over the list, not under it.
                    (backEnter() togetherWith backExit()).apply { targetContentZIndex = -1f }
                } else {
                    openEnter() togetherWith openExit()
                }
            },
        ) { notice ->
            // Opaque, so the two never show through each other mid-gesture.
            Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
                if (notice == null) {
                    Overview(all, version, listState) { saved = it.saved() }
                } else {
                    Terms(notice, all.texts)
                }
            }
        }
    }
}

@Composable
private fun Overview(
    licences: Licences,
    version: String,
    state: LazyListState,
    open: (Opened) -> Unit,
) {
    val uri = LocalUriHandler.current
    LazyColumn(Modifier.fillMaxSize(), state = state, contentPadding = PaddingValues(bottom = 24.dp)) {
        item(key = "own") {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(stringResource(R.string.licences_own_title), style = MaterialTheme.typography.titleMedium)
                Text(
                    stringResource(R.string.licences_own_text),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = { open(Opened(null, 0)) },
                    ) { Text(stringResource(R.string.licences_licence)) }
                    OutlinedButton(
                        onClick = { open(Opened(null, 1)) },
                    ) { Text(stringResource(R.string.licences_notice)) }
                    OutlinedButton(
                        onClick = { uri.openUri(SOURCE + version) },
                    ) { Text(stringResource(R.string.licences_source)) }
                }
            }
        }
        for (origin in Origin.entries) {
            val notices = licences.sections.getValue(origin)
            item(key = "head/$origin") {
                Text(
                    stringResource(origin.title()) + " · " + notices.size,
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.primary,
                    modifier =
                        Modifier
                            .padding(
                                start = 16.dp,
                                end = 16.dp,
                                top = 20.dp,
                                bottom = 4.dp,
                            ).semantics { heading() },
                )
            }
            items(notices.size, key = { "$origin/$it" }) { index ->
                val notice = notices[index]
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clickable(role = Role.Button) { open(Opened(origin, index)) }
                        .padding(horizontal = 16.dp, vertical = 10.dp),
                ) {
                    Text(notice.name, style = MaterialTheme.typography.bodyLarge)
                    Text(
                        listOfNotNull(notice.version, notice.license).joinToString(" · "),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}

@Composable
private fun Terms(
    notice: Notice,
    texts: List<String>,
) {
    val uri = LocalUriHandler.current
    // A long text is shown in paragraphs, so it never lays out all at once.
    val paragraphs = remember(notice) { notice.texts.flatMap { reflow(texts[it]) } }
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item(key = "about") {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                listOfNotNull(notice.version, notice.license).takeIf { it.isNotEmpty() }?.let {
                    Text(it.joinToString(" · "), style = MaterialTheme.typography.bodyMedium)
                }
                notice.url?.let { url ->
                    Text(
                        url,
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.clickable(role = Role.Button) { uri.openUri(url) },
                    )
                }
                if (notice.texts.isEmpty()) {
                    Text(
                        stringResource(
                            R.string.licences_no_text,
                            notice.license ?: stringResource(R.string.licences_unstated),
                        ),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
        items(paragraphs) { paragraph ->
            SelectionContainer {
                Text(paragraph, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.fillMaxWidth())
            }
        }
    }
}

private fun Origin.title() =
    when (this) {
        Origin.Native -> R.string.licences_native
        Origin.Rust -> R.string.licences_rust
        Origin.Android -> R.string.licences_android
        Origin.FontsAndIcons -> R.string.licences_fonts
    }
