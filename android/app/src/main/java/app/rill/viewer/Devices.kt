package app.rill.viewer

import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions

@Composable
internal fun Devices(model: ViewerModel) {
    var pairingScreen by rememberSaveable { mutableStateOf(false) }
    var code by rememberSaveable { mutableStateOf("") }
    var label by rememberSaveable { mutableStateOf("Android viewer") }
    var remove by remember { mutableStateOf<Remote?>(null) }
    val focus = LocalFocusManager.current
    val scanner = rememberLauncherForActivityResult(ScanContract()) { result ->
        result.contents?.let { code = it; pairingScreen = true }
    }
    fun closePairing() {
        focus.clearFocus()
        pairingScreen = false
    }
    BackHandler(enabled = pairingScreen && !model.pairing) { closePairing() }
    Box(Modifier.fillMaxSize().safeDrawingPadding().imePadding(), contentAlignment = Alignment.TopCenter) {
        key(pairingScreen) {
            Column(Modifier.widthIn(max = 560.dp).fillMaxWidth().verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp, vertical = 16.dp).semantics { testTagsAsResourceId = true },
                verticalArrangement = Arrangement.spacedBy(16.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (pairingScreen) IconButton(onClick = ::closePairing, enabled = !model.pairing) {
                        Icon(painterResource(R.drawable.rill_back), "Back to devices")
                    } else Image(painterResource(R.drawable.rill_icon), null, Modifier.size(32.dp))
                    Text("Rill", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                }
                Text(if (pairingScreen) "Add a device" else "Devices", style = MaterialTheme.typography.headlineMedium,
                    fontWeight = FontWeight.SemiBold)
                if (pairingScreen) {
                    Text("On your PC, open Share this PC and choose a viewing or full-control invitation.",
                        color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Button(onClick = { scanner.launch(ScanOptions().setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                        .setPrompt("Scan a Rill pairing code").setBeepEnabled(false).setOrientationLocked(false)) },
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), enabled = !model.pairing) { Text("Scan QR code") }
                    OutlinedTextField(label, { label = it.take(48) }, label = { Text("Device name") },
                        singleLine = true, modifier = Modifier.fillMaxWidth(), enabled = !model.pairing,
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Next))
                    OutlinedTextField(code, { code = it.take(3200) }, label = { Text("Pairing code") },
                        modifier = Modifier.fillMaxWidth(), maxLines = 3, enabled = !model.pairing,
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                        keyboardActions = KeyboardActions(onDone = { focus.clearFocus() }))
                    if (model.pairError.isNotEmpty()) Text(model.pairError, color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                    OutlinedButton(onClick = { focus.clearFocus(); model.pair(code, label) },
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), enabled = code.isNotBlank() && !model.pairing) {
                        Text(if (model.pairing) "Pairing…" else "Pair device")
                    }
                } else {
                    if (model.hosts.isEmpty()) Text("Pair your Windows PC to view its desktop here.",
                        color = MaterialTheme.colorScheme.onSurfaceVariant)
                    for (device in model.hosts) key(device.id) {
                        var menu by remember { mutableStateOf(false) }
                        Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surface) {
                            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.fillMaxWidth()) {
                                Row(Modifier.weight(1f).testTag("connect-" + device.id)
                                    .clickable(onClickLabel = "Connect") { model.connect(device) }.padding(16.dp),
                                    horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                                    Box(Modifier.size(42.dp).background(MaterialTheme.colorScheme.surfaceVariant,
                                        RoundedCornerShape(12.dp)), contentAlignment = Alignment.Center) {
                                        Icon(painterResource(R.drawable.rill_monitor), null, tint = MaterialTheme.colorScheme.primary)
                                    }
                                    Column {
                                        Text(device.label, style = MaterialTheme.typography.titleMedium,
                                            maxLines = 2, overflow = TextOverflow.Ellipsis)
                                        Text(if (device.canControl) "Full control" else "View only", style = MaterialTheme.typography.bodySmall,
                                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                                    }
                                }
                                Box {
                                    IconButton(onClick = { menu = true }) {
                                        Icon(painterResource(R.drawable.rill_more), "Options for " + device.label)
                                    }
                                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                                        DropdownMenuItem(text = { Text("Remove device") }, onClick = { menu = false; remove = device })
                                    }
                                }
                            }
                        }
                    }
                    Button(onClick = { pairingScreen = true }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                        Text("Add a device")
                    }
                    AppUpdates()
                }
            }
        }
    }
    remove?.let { device ->
        AlertDialog(onDismissRequest = { remove = null }, title = { Text("Remove " + device.label + "?") },
            text = { Text("You can pair this PC again with a new invitation.") },
            confirmButton = { TextButton(onClick = { model.forget(device); remove = null }) { Text("Remove") } },
            dismissButton = { TextButton(onClick = { remove = null }) { Text("Cancel") } })
    }
}
