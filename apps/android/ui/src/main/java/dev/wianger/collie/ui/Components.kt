package dev.wianger.collie.ui

import android.text.format.DateUtils
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

@Composable
fun StatusDot(
    color: Color,
    modifier: Modifier = Modifier,
    size: Dp = 8.dp,
) {
    Box(modifier.size(size).background(color, CircleShape))
}

/** "3 min ago", in the phone's language. */
fun ago(millis: Long): String =
    DateUtils
        .getRelativeTimeSpanString(
            millis,
            System.currentTimeMillis(),
            DateUtils.MINUTE_IN_MILLIS,
            DateUtils.FORMAT_ABBREV_RELATIVE,
        ).toString()

@Composable
fun EmptyState(
    icon: Int,
    text: String,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(painterResource(icon), null, Modifier.size(40.dp), tint = MaterialTheme.colorScheme.outline)
        Text(
            text,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 12.dp),
        )
    }
}

/** One choice of an approval, as the card shows it. */
@Immutable
data class ChoiceButton(
    val id: String,
    val label: String,
    /** Rejecting choices draw quieter than allowing ones. */
    val rejects: Boolean,
    /** A choice that answers every later time too draws quieter than one for this time. */
    val lasting: Boolean = false,
)

/** An agent asking before it acts, with its choices. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ApprovalCard(
    title: String,
    summary: String?,
    command: String?,
    cwd: String?,
    origin: String?,
    choices: List<ChoiceButton>,
    busy: Boolean,
    onChoose: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    Card(
        modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.tertiaryContainer),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            origin?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Text(title, style = MaterialTheme.typography.titleMedium)
            summary?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
            command?.let { CodeBlock(if (cwd != null) "$cwd\n$ $it" else "$ $it") }
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                // Allowing this once is the answer the card leads with; allowing it
                // for good is weightier and quieter; saying no is quietest.
                for (choice in choices) {
                    val tertiary = MaterialTheme.colorScheme.tertiary
                    when {
                        choice.rejects ->
                            TextButton(onClick = { onChoose(choice.id) }, enabled = !busy) {
                                Text(choice.label, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        choice.lasting ->
                            OutlinedButton(
                                onClick = { onChoose(choice.id) },
                                enabled = !busy,
                                border = BorderStroke(1.dp, tertiary),
                                colors = ButtonDefaults.outlinedButtonColors(contentColor = tertiary),
                            ) { Text(choice.label) }
                        else ->
                            Button(
                                onClick = { onChoose(choice.id) },
                                enabled = !busy,
                                colors = ButtonDefaults.buttonColors(containerColor = tertiary),
                            ) { Text(choice.label) }
                    }
                }
            }
        }
    }
}
