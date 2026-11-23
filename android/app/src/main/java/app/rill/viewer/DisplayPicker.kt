package app.rill.viewer

import androidx.compose.foundation.layout.padding
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import org.json.JSONObject

data class DisplayChoice(val id: String, val label: String, val primary: Boolean)

data class DisplayCatalog(val choices: List<DisplayChoice>, val selected: String?, val canSelect: Boolean) {
    companion object {
        fun parse(message: JSONObject): DisplayCatalog? {
            val items = message.optJSONArray("displays") ?: return null
            val choices = (0 until items.length()).mapNotNull { index ->
                val item = items.optJSONObject(index) ?: return@mapNotNull null
                val id = item.optString("id")
                val label = item.optString("label")
                if (id.isEmpty() || label.isEmpty()) null else DisplayChoice(id, label, item.optBoolean("primary"))
            }
            return DisplayCatalog(choices, message.optString("selected").takeUnless { message.isNull("selected") },
                message.optBoolean("can_select"))
        }
    }
}

@Composable
internal fun DisplayPicker(catalog: DisplayCatalog, select: (String) -> Unit) {
    val canSwitch = catalog.canSelect && catalog.choices.size > 1
    Text(if (canSwitch) "Switch monitor" else "Shared monitor", Modifier.padding(start = 16.dp, top = 8.dp),
        style = MaterialTheme.typography.labelMedium)
    if (!canSwitch) {
        val current = catalog.choices.find { it.id == catalog.selected }
        Text(current?.monitorLabel() ?: "Waiting for monitor", Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
            style = MaterialTheme.typography.bodyMedium)
        return
    }
    for (choice in catalog.choices) {
        val isSelected = choice.id == catalog.selected
        DropdownMenuItem(
            text = {
                Text(choice.monitorLabel(), maxLines = 2, overflow = TextOverflow.Ellipsis,
                    color = if (isSelected) MaterialTheme.colorScheme.onSurface else Color.Unspecified)
            },
            trailingIcon = if (isSelected) ({
                Text("Current", color = MaterialTheme.colorScheme.onSurface, style = MaterialTheme.typography.labelSmall)
            }) else null,
            modifier = Modifier.semantics { selected = isSelected },
            enabled = !isSelected,
            onClick = { select(choice.id) },
        )
    }
}

private fun DisplayChoice.monitorLabel() = label + if (primary) " (primary)" else ""
