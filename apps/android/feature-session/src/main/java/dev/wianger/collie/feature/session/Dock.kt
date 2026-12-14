package dev.wianger.collie.feature.session

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.Crossfade
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.Placeable
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.Choice
import dev.wianger.collie.core.SessionState
import dev.wianger.collie.core.describe
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.JetBrainsMono
import dev.wianger.collie.ui.RollingNumber
import dev.wianger.collie.ui.Shimmer
import dev.wianger.collie.ui.StatusDot
import dev.wianger.collie.ui.reducedMotion
import kotlinx.coroutines.delay
import dev.wianger.collie.ui.Collie as Tokens
import dev.wianger.collie.ui.R as Icons

/**
 * What floats at the foot of a live session: what the agent asks, over the
 * composer, in one piece; an approval opens out of the composer's top.
 */
@Composable
internal fun Dock(
    model: SessionViewModel,
    state: SessionState,
    pending: List<Pending>,
    answers: Map<String, Answer>,
    sending: Boolean,
    agent: String?,
    onSettings: (() -> Unit)?,
    onSent: () -> Unit,
    modifier: Modifier = Modifier,
) {
    // A pill while it is one row alone; a card with two rows or an approval above.
    var twoRows by remember { mutableStateOf(false) }
    val corner by animateDpAsState(
        if (twoRows || state.approvals.isNotEmpty()) 22.dp else 26.dp,
        CollieMotion.snappy(),
        label = "corner",
    )
    Surface(
        color = Tokens.colors.raised,
        shape = RoundedCornerShape(corner),
        shadowElevation = 3.dp,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column {
            Approvals(state.approvals, answers, model::resolve)
            Composer(model, state, pending, sending, agent, onSettings, onSent) { twoRows = it }
        }
    }
}

/** The first approval waiting, held a moment once answered so the answer is seen. */
@Composable
private fun Approvals(
    approvals: List<Approval>,
    answers: Map<String, Answer>,
    onChoose: (Approval, String) -> Unit,
) {
    val head = approvals.firstOrNull()
    // The one this phone just answered, kept in sight for the dwell after it goes.
    var leaving by remember { mutableStateOf<Approval?>(null) }
    var previous by remember { mutableStateOf<Approval?>(null) }
    LaunchedEffect(head?.requestId) {
        val gone = previous
        previous = head
        // The approval may leave before the host's reply to the answer lands: either way it was heard.
        val answered = gone?.let { answers[it.requestId] }
        if (gone != null && gone.requestId != head?.requestId && answered != null && answered !is Answer.Failed) {
            leaving = gone
            // Cut short when the head changes again: then it must not stay in sight for good.
            try {
                delay(CollieMotion.DWELL_CONFIRM_MS)
            } finally {
                leaving = null
            }
        }
    }
    val shown = leaving ?: head
    // What the panel showed last, for it to fold away with.
    var last by remember { mutableStateOf(shown) }
    LaunchedEffect(shown) { if (shown != null) last = shown }
    AnimatedVisibility(
        visible = shown != null,
        enter =
            expandVertically(CollieMotion.StandardSize, expandFrom = Alignment.Bottom) +
                fadeIn(tween(CollieMotion.FADE_STANDARD_MS)),
        exit =
            shrinkVertically(CollieMotion.StandardSize, shrinkTowards = Alignment.Bottom) +
                fadeOut(tween(CollieMotion.FADE_FAST_MS)),
    ) {
        val approval = shown ?: last ?: return@AnimatedVisibility
        AnimatedContent(
            targetState = approval,
            contentKey = { it.requestId },
            transitionSpec = {
                (slideInHorizontally(CollieMotion.StandardOffset) { it / 4 } + fadeIn()) togetherWith
                    (slideOutHorizontally(CollieMotion.StandardOffset) { -it / 4 } + fadeOut()) using
                    SizeTransform(clip = false)
            },
            label = "approval",
        ) { panel ->
            // One that is leaving was the first, and still counts until it has gone.
            val going = panel.requestId == leaving?.requestId
            val position = if (going) 0 else approvals.indexOfFirst { it.requestId == panel.requestId }
            ApprovalPanel(
                approval = panel,
                answer = answers[panel.requestId]?.let { if (going) Answer.Sent(it.choice) else it },
                position = position.takeIf { p -> p >= 0 }?.plus(1),
                count = approvals.size + if (going) 1 else 0,
                onChoose = { choice -> onChoose(panel, choice) },
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ApprovalPanel(
    approval: Approval,
    answer: Answer?,
    position: Int?,
    count: Int,
    onChoose: (String) -> Unit,
) {
    val amber = MaterialTheme.colorScheme.tertiary
    Column {
        Row(
            Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.tertiaryContainer.copy(alpha = 0.45f))
                .padding(horizontal = 16.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            StatusDot(amber)
            Spacer(Modifier.width(10.dp))
            Text(
                stringResource(R.string.approval_heading, approval.title),
                style = MaterialTheme.typography.labelLarge,
                color = amber,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (count > 1 && position != null) {
                Row(
                    Modifier
                        .padding(start = 8.dp)
                        .clip(CircleShape)
                        .background(amber.copy(alpha = 0.14f))
                        .padding(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    val style = MaterialTheme.typography.labelSmall
                    RollingNumber(position, style = style, color = amber)
                    Text(" / ", style = style, color = amber)
                    RollingNumber(count, style = style, color = amber)
                }
            }
        }
        // However long the question, its choices stay in reach: the details
        // take at most a third of the screen and scroll, the whole of them
        // a tap away.
        val details = rememberScrollState()
        val most = with(LocalDensity.current) { (LocalWindowInfo.current.containerSize.height * 0.35f).toDp() }
        var whole by remember(approval.requestId) { mutableStateOf(false) }
        Column(
            Modifier
                .heightIn(max = most)
                .verticalScroll(details)
                .padding(start = 16.dp, end = 16.dp, top = 10.dp, bottom = 6.dp),
        ) {
            ApprovalDetails(approval)
        }
        if (details.maxValue > 0) {
            TextButton(onClick = { whole = true }, Modifier.padding(start = 4.dp)) {
                Text(stringResource(R.string.approval_show_all))
            }
        }
        if (whole) {
            ModalBottomSheet(onDismissRequest = { whole = false }) {
                Column(
                    Modifier
                        .verticalScroll(rememberScrollState())
                        .padding(start = 16.dp, end = 16.dp, bottom = 24.dp),
                ) {
                    Text(
                        approval.title,
                        style = MaterialTheme.typography.titleMedium,
                        modifier = Modifier.padding(bottom = 12.dp),
                    )
                    ApprovalDetails(approval)
                }
            }
        }
        for (choice in approval.choices) {
            key(choice.id) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f))
                ChoiceRow(choice, answer, onChoose)
            }
        }
        // Kept while the caption folds away, so it does not blank on the way out.
        val failed = (answer as? Answer.Failed)?.why?.describe(LocalResources.current)
        val lastWhy = remember { arrayOfNulls<String>(1) }
        SideEffect { if (failed != null) lastWhy[0] = failed }
        val why = failed ?: lastWhy[0]
        AnimatedVisibility(
            visible = answer is Answer.Failed,
            enter = expandVertically(CollieMotion.StandardSize) + fadeIn(tween(140)),
            exit = shrinkVertically(CollieMotion.StandardSize) + fadeOut(tween(CollieMotion.FADE_FAST_MS)),
        ) {
            Text(
                why?.let { stringResource(R.string.approval_failed, it) }.orEmpty(),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
            )
        }
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f))
    }
}

/** What an approval asks: its summary, and the command it would run, where. */
@Composable
private fun ApprovalDetails(approval: Approval) {
    approval.summary?.let {
        Text(it, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(bottom = 8.dp))
    }
    approval.command?.let { command ->
        Column(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(Tokens.colors.inset)
                .padding(horizontal = 12.dp, vertical = 10.dp),
        ) {
            approval.cwd?.let {
                Text(it, style = CodeStyle, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
            }
            Text("$ $command", style = CodeStyle)
        }
    }
}

/** One answer: it morphs in place as it goes out, and shakes if the host says no. */
@Composable
private fun ChoiceRow(
    choice: Choice,
    answer: Answer?,
    onChoose: (String) -> Unit,
) {
    val mine = answer?.choice == choice.id
    val settling = answer != null && answer !is Answer.Failed
    val dim =
        animateFloatAsState(
            if (settling && !mine) 0.32f else 1f,
            tween(CollieMotion.FADE_FAST_MS),
            label = "dim",
        )
    val haptics = LocalHapticFeedback.current
    val shake = remember { Animatable(0f) }
    val step = with(LocalDensity.current) { 1.dp.toPx() }
    val still = reducedMotion()
    // Only a change seen here answers: coming back to a failed answer must not shake again.
    var seen by remember { mutableStateOf(answer) }
    LaunchedEffect(answer) {
        val was = seen
        seen = answer
        if (!mine || was !is Answer.Sending) return@LaunchedEffect
        when (answer) {
            is Answer.Sent -> haptics.performHapticFeedback(HapticFeedbackType.Confirm)
            is Answer.Failed -> {
                haptics.performHapticFeedback(HapticFeedbackType.Reject)
                if (!still) {
                    shake.animateTo(
                        0f,
                        keyframes {
                            durationMillis = 260
                            -6f * step at 50
                            5f * step at 110
                            -3f * step at 170
                        },
                    )
                }
            }
            else -> {}
        }
    }
    val tint =
        when {
            choice.rejects -> MaterialTheme.colorScheme.error
            else -> MaterialTheme.colorScheme.onSurface
        }
    val icon =
        when {
            choice.rejects -> Icons.drawable.ic_x
            choice.lasting -> Icons.drawable.ic_circle_dot
            else -> Icons.drawable.ic_check
        }
    Row(
        Modifier
            .fillMaxWidth()
            .graphicsLayer {
                alpha = dim.value
                translationX = shake.value
            }.clickable(enabled = !settling) { onChoose(choice.id) }
            .heightIn(min = 52.dp)
            .padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(painterResource(icon), null, Modifier.size(18.dp), tint = tint)
        Spacer(Modifier.width(14.dp))
        Shimmer(mine && answer is Answer.Sending) {
            AnimatedContent(
                targetState = if (mine) answer else null,
                contentKey = { it?.javaClass },
                transitionSpec = {
                    (fadeIn(tween(100)) + scaleIn(initialScale = 0.94f)) togetherWith fadeOut(tween(80))
                },
                label = "choice",
            ) { state ->
                Text(
                    when (state) {
                        is Answer.Sending -> stringResource(R.string.approval_sending)
                        is Answer.Sent ->
                            stringResource(
                                if (choice.rejects) R.string.approval_denied else R.string.approval_allowed,
                            )
                        else -> choice.label
                    },
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = if (!choice.rejects && !choice.lasting) FontWeight.Medium else null,
                    color = tint,
                )
            }
        }
    }
}

@Composable
private fun Composer(
    model: SessionViewModel,
    state: SessionState,
    pending: List<Pending>,
    sending: Boolean,
    agent: String?,
    onSettings: (() -> Unit)?,
    onSent: () -> Unit,
    onTwoRows: (Boolean) -> Unit,
) {
    val resolver = LocalContext.current.contentResolver
    val haptics = LocalHapticFeedback.current
    val draft = model.draft
    SideEffect { model.swallowed = { haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove) } }
    val text = draft.editor
    var attach by remember { mutableStateOf(false) }
    val images =
        rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) { uris ->
            uris.forEach { model.attach(resolver, it) }
        }
    val files =
        rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
            uris.forEach { model.attach(resolver, it) }
        }
    val running = state.runningTurn != null
    val ready = pending.all { it.uploaded != null } && (text.text.isNotBlank() || pending.isNotEmpty()) && !sending

    // A send that failed comes back: in place of an empty field, or above
    // what was typed since, so neither is lost.
    val unsent by model.unsent.collectAsStateWithLifecycle()
    LaunchedEffect(unsent) {
        val back = unsent ?: return@LaunchedEffect
        draft.set(back + draft.draft)
        model.tookUnsent()
    }

    // An `@` at the start of a word opens the picker; it follows the query
    // as it is typed and closes once the cursor leaves it.
    val query by remember { derivedStateOf { draft.query } }
    LaunchedEffect(query?.text, query == null) { model.find(query?.text) }
    val picker by model.picker.collectAsStateWithLifecycle()

    fun send(steer: Boolean) {
        if (model.send(draft.draft, steer)) {
            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            draft.clear()
            onSent()
        }
    }
    // Two rows once the draft wraps or breaks a line, carries files or can
    // be queued; one again only once it is empty, so a draft never flips
    // between the two as its width changes.
    var wrapped by remember { mutableStateOf(false) }
    val empty = text.text.isEmpty()
    LaunchedEffect(empty) { if (empty) wrapped = false }
    val twoRows = wrapped || '\n' in text.text || pending.isNotEmpty() || (running && ready)
    SideEffect { onTwoRows(twoRows) }
    // Every part moves between its places in the two layouts with one spring.
    val rows by animateFloatAsState(if (twoRows) 1f else 0f, CollieMotion.standard(), label = "rows")
    val hint =
        when {
            state.approvals.isNotEmpty() -> stringResource(R.string.composer_instead_hint)
            running -> stringResource(R.string.composer_steer_hint, state.runningTurn ?: 0)
            else ->
                (modelName(state.config) ?: agent)?.let { stringResource(R.string.composer_agent_hint, it) }
                    ?: stringResource(R.string.composer_hint)
        }
    val textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface)
    val chip = MaterialTheme.colorScheme.primary
    val mentionTint = remember(chip) { draft.tint(chip.copy(alpha = 0.12f), chip) }
    // Stop only when there is nothing at all to send: half-typed or uploading, the button waits.
    val stop = running && text.text.isBlank() && pending.isEmpty()

    Column(Modifier.animateContentSize(CollieMotion.StandardSize).padding(vertical = 2.dp)) {
        val open = LocalOpenFile.current
        FilePicker(
            picker,
            onPreview = open?.let { { hit: PickHit -> it(hit.source(model.session), null) } },
        ) { hit ->
            query?.let { draft.pick(it, hit) }
            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
        }
        if (pending.isNotEmpty()) {
            LazyRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                contentPadding = PaddingValues(start = 12.dp, end = 12.dp, top = 8.dp),
            ) {
                items(pending, key = { it.key }) { file ->
                    Attachment(file, onDrop = { model.drop(file.key) }, onRetry = { model.retry(resolver, file.key) })
                }
            }
        }
        Layout(
            contents =
                listOf(
                    {
                        Box {
                            IconButton(onClick = { attach = true }) {
                                Icon(
                                    painterResource(Icons.drawable.ic_paperclip),
                                    stringResource(R.string.composer_attach),
                                    Modifier.size(20.dp),
                                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            DropdownMenu(expanded = attach, onDismissRequest = { attach = false }) {
                                DropdownMenuItem(text = { Text(stringResource(R.string.composer_images)) }, onClick = {
                                    attach = false
                                    images.launch(
                                        PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                                    )
                                })
                                DropdownMenuItem(text = { Text(stringResource(R.string.composer_files)) }, onClick = {
                                    attach = false
                                    files.launch(arrayOf("*/*"))
                                })
                            }
                        }
                    },
                    {
                        BasicTextField(
                            state = text,
                            inputTransformation = draft.input,
                            outputTransformation = mentionTint,
                            textStyle = textStyle,
                            cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                            lineLimits = TextFieldLineLimits.MultiLine(maxHeightInLines = 6),
                            onTextLayout = { layout -> if ((layout()?.lineCount ?: 1) > 1) wrapped = true },
                            modifier = Modifier.padding(horizontal = 4.dp, vertical = 12.dp),
                            decorator = { field ->
                                Box {
                                    if (text.text.isEmpty()) {
                                        Crossfade(
                                            hint,
                                            animationSpec = tween(CollieMotion.FADE_FAST_MS),
                                            label = "hint",
                                        ) {
                                            Text(
                                                it,
                                                style = textStyle,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.65f),
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis,
                                            )
                                        }
                                    }
                                    field()
                                }
                            },
                        )
                    },
                    { modeName(state.config)?.let { ModeLabel(it, onSettings) } },
                    {
                        if (running && ready) {
                            QuietButton(
                                stringResource(R.string.composer_queue_short),
                                stringResource(R.string.composer_queue),
                            ) { send(steer = false) }
                        }
                    },
                    {
                        SendButton(
                            stop = stop,
                            enabled = ready || stop,
                            steer = running,
                            onSend = { send(steer = running) },
                            onStop = model::cancel,
                        )
                    },
                ),
            modifier = Modifier.fillMaxWidth(),
        ) { (attachSlot, fieldSlot, modeSlot, queueSlot, sendSlot), constraints ->
            val width = constraints.maxWidth
            val edge = 6.dp.roundToPx()
            val loose = constraints.copy(minWidth = 0, minHeight = 0)
            val clip = attachSlot.first().measure(loose)
            val send = sendSlot.first().measure(loose)
            val mode = modeSlot.firstOrNull()?.measure(loose)
            val queue = queueSlot.firstOrNull()?.measure(loose)
            val modeWidth = mode?.width ?: 0
            // The draft takes the whole width on its own row, what is left beside the controls on one.
            val fieldWidth =
                if (twoRows) width - 2 * 8.dp.roundToPx() else width - 2 * edge - clip.width - modeWidth - send.width
            val field = fieldSlot.first().measure(Constraints.fixedWidth(fieldWidth.coerceAtLeast(0)))
            val row = maxOf(52.dp.roundToPx(), field.height)
            // The controls' row tucks into the draft's bottom padding.
            val bar = 44.dp.roundToPx()
            val top = field.height - 6.dp.roundToPx()
            layout(width, if (twoRows) top + bar else row) {
                val progress = rows

                fun Placeable.at(
                    one: IntOffset,
                    two: IntOffset,
                ) = place(lerp(one, two, progress))

                fun Placeable.mid(within: Int) = (within - height) / 2
                val sendX = width - edge - send.width
                val modeX = sendX - modeWidth
                clip.at(IntOffset(edge, clip.mid(row)), IntOffset(edge, top + clip.mid(bar)))
                field.at(IntOffset(edge + clip.width, field.mid(row)), IntOffset(8.dp.roundToPx(), 0))
                send.at(IntOffset(sendX, send.mid(row)), IntOffset(sendX, top + send.mid(bar)))
                mode?.at(IntOffset(modeX, mode.mid(row)), IntOffset(modeX, top + mode.mid(bar)))
                queue?.at(
                    IntOffset(modeX - queue.width, queue.mid(row)),
                    IntOffset(modeX - queue.width, top + queue.mid(bar)),
                )
            }
        }
    }
}

/** A file going with the next prompt: tapped, it is dropped; one that failed is tried again, its x dropping it. */
@Composable
private fun Attachment(
    file: Pending,
    onDrop: () -> Unit,
    onRetry: () -> Unit,
) {
    val failed = file.failed != null
    Row(
        Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(Tokens.colors.inset)
            .clickable(
                onClickLabel = stringResource(if (failed) R.string.composer_retry else R.string.composer_remove),
                onClick = if (failed) onRetry else onDrop,
            ).padding(start = 10.dp, end = 6.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            when {
                file.failed != null -> stringResource(R.string.composer_upload_failed, file.name)
                file.uploaded == null -> stringResource(R.string.composer_uploading, file.name)
                else -> file.name
            },
            style = MaterialTheme.typography.labelMedium,
            color = if (file.failed != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.widthIn(max = 180.dp),
        )
        Icon(
            painterResource(Icons.drawable.ic_x),
            if (failed) stringResource(R.string.composer_remove) else null,
            Modifier
                .size(14.dp)
                .then(if (failed) Modifier.clickable(onClick = onDrop) else Modifier),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** The agent's mode, quietly, by the thumb; it opens the agent's settings. */
@Composable
private fun ModeLabel(
    mode: String,
    onSettings: (() -> Unit)?,
) {
    Box(
        Modifier
            .minimumInteractiveComponentSize()
            .clip(CircleShape)
            .clickable(enabled = onSettings != null, onClickLabel = stringResource(R.string.session_settings)) {
                onSettings?.invoke()
            }.padding(horizontal = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        AnimatedContent(
            mode,
            transitionSpec = {
                (fadeIn(tween(CollieMotion.FADE_FAST_MS)) + slideInVertically { it / 3 }) togetherWith
                    (fadeOut(tween(CollieMotion.FADE_FAST_MS)) + slideOutVertically { -it / 3 })
            },
            label = "mode",
        ) {
            Text(
                it.uppercase(),
                style =
                    MaterialTheme.typography.labelMedium.copy(
                        fontFamily = JetBrainsMono,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                    ),
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.widthIn(max = 120.dp),
            )
        }
    }
}

/** A borderless word that acts: [label] shown, [action] read aloud. */
@Composable
private fun QuietButton(
    label: String,
    action: String,
    onClick: () -> Unit,
) {
    Box(
        Modifier
            .minimumInteractiveComponentSize()
            .clip(CircleShape)
            .clickable(onClickLabel = action, onClick = onClick)
            .padding(horizontal = 10.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

/** Send, or, while a turn runs and there is nothing to send, stop: one button that turns into the other. */
@Composable
private fun SendButton(
    stop: Boolean,
    enabled: Boolean,
    steer: Boolean,
    onSend: () -> Unit,
    onStop: () -> Unit,
) {
    val fill by animateColorAsState(
        if (enabled) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceContainerHighest,
        tween(CollieMotion.FADE_STANDARD_MS),
        label = "fill",
    )
    val ink = if (enabled) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.outline
    Box(
        Modifier
            .minimumInteractiveComponentSize()
            .size(36.dp)
            .clip(CircleShape)
            .background(fill)
            .clickable(enabled = enabled) { if (stop) onStop() else onSend() },
        contentAlignment = Alignment.Center,
    ) {
        AnimatedContent(
            stop,
            transitionSpec = {
                (scaleIn(CollieMotion.SnappyFloat, 0.8f) + fadeIn(tween(120))) togetherWith
                    (scaleOut(targetScale = 0.8f) + fadeOut(tween(90)))
            },
            label = "send",
        ) { stopping ->
            if (stopping) {
                Icon(
                    painterResource(Icons.drawable.ic_square),
                    stringResource(R.string.composer_stop),
                    Modifier.size(14.dp),
                    tint = ink,
                )
            } else {
                Icon(
                    painterResource(Icons.drawable.ic_send),
                    stringResource(if (steer) R.string.composer_steer else R.string.composer_send),
                    Modifier.size(18.dp),
                    tint = ink,
                )
            }
        }
    }
}
