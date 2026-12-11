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
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.InputChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.wianger.collie.core.Approval
import dev.wianger.collie.core.Choice
import dev.wianger.collie.core.SessionState
import dev.wianger.collie.ui.CodeStyle
import dev.wianger.collie.ui.CollieMotion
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
    Surface(
        color = Tokens.colors.raised,
        shape = RoundedCornerShape(24.dp),
        shadowElevation = 3.dp,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column {
            Approvals(state.approvals, answers, model::resolve)
            Composer(model, state, pending, sending, agent, onSettings, onSent)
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
        Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 10.dp, bottom = 6.dp)) {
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
        for (choice in approval.choices) {
            key(choice.id) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f))
                ChoiceRow(choice, answer, onChoose)
            }
        }
        // Kept while the caption folds away, so it does not blank on the way out.
        val failed = (answer as? Answer.Failed)?.why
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
) {
    val resolver = LocalContext.current.contentResolver
    val haptics = LocalHapticFeedback.current
    val text = rememberTextFieldState()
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
        val since = text.text.toString()
        text.setTextAndPlaceCursorAtEnd(if (since.isBlank()) back else "$back\n\n$since")
        model.tookUnsent()
    }

    fun send(steer: Boolean) {
        if (model.send(text.text.toString(), steer)) {
            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            text.clearText()
            onSent()
        }
    }
    Column(Modifier.animateContentSize(CollieMotion.StandardSize).padding(horizontal = 6.dp, vertical = 6.dp)) {
        if (pending.isNotEmpty()) {
            LazyRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                contentPadding = PaddingValues(horizontal = 8.dp),
            ) {
                items(pending, key = { it.key }) { file ->
                    InputChip(
                        selected = false,
                        onClick = { model.drop(file.key) },
                        label = {
                            Text(
                                when {
                                    file.failed != null -> stringResource(R.string.composer_upload_failed, file.name)
                                    file.uploaded == null -> stringResource(R.string.composer_uploading, file.name)
                                    else -> file.name
                                },
                                maxLines = 1,
                            )
                        },
                        trailingIcon = {
                            Icon(
                                painterResource(Icons.drawable.ic_x),
                                stringResource(R.string.composer_remove),
                                Modifier.size(16.dp),
                            )
                        },
                    )
                }
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box {
                IconButton(onClick = { attach = true }) {
                    Icon(
                        painterResource(Icons.drawable.ic_paperclip),
                        stringResource(R.string.composer_attach),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                DropdownMenu(expanded = attach, onDismissRequest = { attach = false }) {
                    DropdownMenuItem(text = { Text(stringResource(R.string.composer_images)) }, onClick = {
                        attach = false
                        images.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                    })
                    DropdownMenuItem(text = { Text(stringResource(R.string.composer_files)) }, onClick = {
                        attach = false
                        files.launch(arrayOf("*/*"))
                    })
                }
            }
            val hint =
                when {
                    state.approvals.isNotEmpty() -> stringResource(R.string.composer_instead_hint)
                    running -> stringResource(R.string.composer_steer_hint, state.runningTurn ?: 0)
                    agent != null -> stringResource(R.string.composer_agent_hint, agent)
                    else -> stringResource(R.string.composer_hint)
                }
            val textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface)
            BasicTextField(
                state = text,
                textStyle = textStyle,
                cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                lineLimits = TextFieldLineLimits.MultiLine(maxHeightInLines = 6),
                modifier = Modifier.weight(1f).padding(vertical = 10.dp),
                decorator = { field ->
                    Box {
                        if (text.text.isEmpty()) {
                            Crossfade(hint, animationSpec = tween(140), label = "hint") {
                                Text(
                                    it,
                                    style = textStyle,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.7f),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        field()
                    }
                },
            )
            modeName(state.config)?.let { mode ->
                ModeChip(mode, onSettings)
            }
            Spacer(Modifier.width(6.dp))
            // Stop only when there is nothing at all to send: half-typed or uploading, the button waits.
            val stop = running && text.text.isBlank() && pending.isEmpty()
            SendButton(
                stop = stop,
                enabled = ready || stop,
                steer = running,
                onSend = { send(steer = running) },
                onStop = model::cancel,
            )
            Spacer(Modifier.width(2.dp))
        }
        if (running && ready) {
            TextButton(onClick = { send(steer = false) }, modifier = Modifier.align(Alignment.End)) {
                Text(stringResource(R.string.composer_queue))
            }
        }
    }
}

/** The agent's mode, where the thumb is; it opens the agent's settings. */
@Composable
private fun ModeChip(
    mode: String,
    onSettings: (() -> Unit)?,
) {
    Row(
        Modifier
            .clip(CircleShape)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable(enabled = onSettings != null) { onSettings?.invoke() }
            .padding(start = 10.dp, end = 6.dp, top = 5.dp, bottom = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        AnimatedContent(
            mode,
            transitionSpec = {
                (fadeIn(tween(150)) + slideInVertically { it / 3 }) togetherWith
                    (fadeOut(tween(100)) + slideOutVertically { -it / 3 })
            },
            label = "mode",
        ) {
            Text(it, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Icon(
            painterResource(Icons.drawable.ic_chevron_down),
            stringResource(R.string.session_settings),
            Modifier.size(14.dp),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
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
            .size(40.dp)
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
                    Modifier.size(16.dp),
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
