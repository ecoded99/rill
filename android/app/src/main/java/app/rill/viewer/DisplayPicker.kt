package app.rill.viewer

import androidx.compose.foundation.layout.padding
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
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
    Text("Shared display", Modifier.padding(start = 16.dp, top = 8.dp),
        style = MaterialTheme.typography.labelMedium)
    for (choice in catalog.choices) {
        val isSelected = choice.id == catalog.selected
        val label = choice.label + if (choice.primary) " (primary)" else ""
        DropdownMenuItem(
            text = { Text(label, maxLines = 2, overflow = TextOverflow.Ellipsis) },
            trailingIcon = if (isSelected) ({ Text("Current", style = MaterialTheme.typography.labelSmall) }) else null,
            modifier = Modifier.semantics { selected = isSelected },
            enabled = catalog.canSelect && !isSelected,
            onClick = { select(choice.id) },
        )
    }
}
