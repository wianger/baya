package dev.wianger.collie.ui

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

/**
 * A tab's top bar: its title on the background, and a hairline that shows
 * once [list] has scrolled, so the bar reads as lifted only when content
 * is under it.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TabTopBar(
    list: LazyListState,
    title: @Composable () -> Unit,
    actions: @Composable RowScope.() -> Unit = {},
) {
    val more by remember { derivedStateOf { list.canScrollBackward } }
    val hairline by animateFloatAsState(if (more) 1f else 0f, tween(160), label = "hairline")
    Column {
        TopAppBar(
            title = title,
            actions = actions,
            colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
        )
        HorizontalDivider(
            Modifier.graphicsLayer { alpha = hairline },
            color = MaterialTheme.colorScheme.outlineVariant,
        )
    }
}

/**
 * One row of a raised card whose rows are separate list items, so each
 * moves on its own: the [first] rounds the top, the [last] the bottom,
 * and rows after the first open with a divider. The card's edge is drawn
 * row by row, leaving the seams between rows open.
 */
@Composable
fun CardRow(
    first: Boolean,
    last: Boolean,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val round = 18.dp
    val shape =
        RoundedCornerShape(
            topStart = if (first) round else 0.dp,
            topEnd = if (first) round else 0.dp,
            bottomStart = if (last) round else 0.dp,
            bottomEnd = if (last) round else 0.dp,
        )
    val edge = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f)
    Surface(
        shape = shape,
        color = Collie.colors.raised,
        modifier =
            modifier.drawWithContent {
                drawContent()
                val stroke = 1.dp.toPx()
                clipRect(
                    top = if (first) -stroke else stroke,
                    bottom = if (last) size.height + stroke else size.height - stroke,
                ) {
                    drawOutline(shape.createOutline(size, layoutDirection, this), edge, style = Stroke(stroke))
                }
            },
    ) {
        Column {
            if (!first) {
                HorizontalDivider(
                    Modifier.padding(horizontal = 16.dp),
                    color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
                )
            }
            content()
        }
    }
}

/** "● wiang-1  Direct · 12 ms": a host heading a group, and how it is reached. */
@Composable
fun HostHeading(
    label: String,
    linked: Boolean,
    reach: String,
    modifier: Modifier = Modifier,
    trailing: @Composable RowScope.() -> Unit = {},
) {
    val colors = Collie.colors
    Row(modifier.padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        StatusDot(if (linked) colors.live else colors.idle)
        Spacer(Modifier.width(10.dp))
        Text(label, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Spacer(Modifier.width(8.dp))
        Text(
            reach,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            modifier = Modifier.weight(1f),
        )
        trailing()
    }
}
