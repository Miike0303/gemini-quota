[English](README.md) | **Español**

# Gemini Quota Monitor (Estilo EarTrumpet para Windows)

Monitor nativo ultraligero en **Rust (`eframe/egui` + `tray-icon`)** disenado para gestionar y observar en tiempo real la **cuota de 5 horas (`5h`)** y la **cuota semanal (`Semanal`)** de **7 o mas cuentas de Google Gemini AI Pro / Ultra** desde la bandeja del sistema de Windows (System Tray).

---

## Caracteristicas Principales

- **Panel en la bandeja del sistema**: se ancla en la esquina inferior derecha, junto al reloj, con cualquier escalado de Windows. Clic izquierdo en el icono muestra u oculta el panel; clic derecho abre el menu (mostrar/ocultar, anclar, sincronizar, salir).
- **Cuota de 5 h y de 7 d por cuenta**: una barra por ventana, con el porcentaje restante y el tiempo hasta la recarga. Las pestanas `Gemini`, `Claude y GPT` y `Ambos` eligen que grupo de modelos de Antigravity se muestra. Las barras son neutras y se vuelven ambar por debajo de 30% y rojas por debajo de 15%.
- **`Usar ahora`**: marca la cuenta que conviene usar en la pestana activa (mas cuota disponible, con prioridad a la ventana de 5 h que esta por recargarse). Sus barras se pintan en verde.
- **`En uso`**: `Marcar en uso` fija la cuenta que estas usando: queda primera en la lista con cualquier orden y es la fila resaltada, aunque no sea la recomendada. `Desmarcar` la suelta; sin cuenta en uso, la fila resaltada es la recomendada.
- **Acciones por cuenta** (al pasar el mouse): `Marcar en uso` o `Desmarcar`, `Sincronizar`, `Editar` y `Quitar`. Quitar pide un segundo clic en `Confirmar`. Clic en el nombre copia el correo.
- **Sincronizacion con Google OAuth**: `Agregar > Vincular cuenta de Google` abre el navegador con selector de cuenta. La cuota se lee de `loadCodeAssist` + `retrieveUserQuotaSummary` en `daily-cloudcode-pa`, que devuelve los limites de 5 h y semanal de "Gemini Models" y "Claude and GPT models". El host `cloudcode-pa` no se usa para la cuota: devuelve un 100% fijo para cualquier cuenta. La sincronizacion automatica corre cada 3 minutos (configurable en `Opciones > Ajustes`).
- **`Iniciar ventanas`**: tras un reinicio de Google, una cuenta al 100 % sin ventana solo empieza a contar cuando se usa. Este boton del pie (visible cuando hay alguna) envia "hola" con Gemini 4 Hydrogen (Low) desde cada una de esas cuentas mediante el CLI oficial `agy`, para que su ventana de 5 h y la semanal empiecen ahora y se recarguen juntas. `agy` y el IDE de Antigravity comparten la sesion de Google guardada en el Administrador de credenciales de Windows (`gemini:antigravity`): la app la cambia a cada cuenta y la restaura al terminar, por eso el boton solo funciona con el IDE y `agy` cerrados. Si se abren durante el proceso, se detiene, restaura la sesion y pide cerrar y volver a abrir Antigravity. Antes de cambiar nada guarda una copia en `%APPDATA%\GeminiQuota\agy_session_backup.json`: si la app se cierra a mitad de camino, o si el IDE se abrio durante el proceso, al abrirse la app restaura la sesion original, pero solo si el llavero todavia tiene una de las cuentas cambiadas (un inicio de sesion nuevo no se toca). Esas llamadas cuentan como uso del CLI y la pestana `Uso` las asigna a la cuenta activa del IDE.
- **Uso (tokens y costo estimado)**: la pestana `Uso` lee los tokens de cada llamada directamente de las bases locales de Antigravity (`~/.gemini/antigravity/conversations/*.db` y `~/.gemini/antigravity-cli/conversations/*.db`; se abren en modo solo lectura y nunca se modifican, aunque SQLite puede crear junto a ellas los archivos auxiliares `-wal` y `-shm`, como cualquier lector): entrada sin cache, entrada en cache, salida (incluye razonamiento) y modelo. Muestra:
  - totales de las ultimas 5 h, hoy, los ultimos 7 dias y el mes;
  - el mismo desglose por cuenta, con el costo estimado de cada una y una fila "Sin cuenta" para lo que no se pudo asignar;
  - el desglose por modelo;
  - cuanta cuota Pro se consumio en cada ventana de 5 h y semanal de cada cuenta;
  - cuanto dura en promedio la cuota de 5 h y la semanal desde el primer uso hasta que queda menos de 1 %, con la ventana mas corta y la mas larga (solo cuentan las ventanas agotadas con la app abierta desde su inicio, con la precision de la sincronizacion);
  - cuanto costo de API absorbe una cuota completa;
  - una comparacion con AI Ultra 5x y 20x.
  
  El costo es una estimacion (tokens x precio publico de API en `src/pricing.rs`): la suscripcion no se cobra por token. Antigravity no guarda con que cuenta se hizo cada llamada, asi que la app registra la cuenta activa (`agy.onboarding.lastLoginUsername` en `%APPDATA%\Antigravity\app_storage.json`) cada 30 s en `%APPDATA%\GeminiQuota\antigravity_accounts.jsonl` (con un latido cada 5 min). Las llamadas hechas mientras la app estaba cerrada no se asignan a ninguna cuenta, y las ventanas con huecos no se usan para estimar el costo por cuota completa.
- **Monitores de seguridad de Antigravity**: en cada paso del agente, Antigravity llama al modelo para revisar la conversacion, y esas llamadas no quedan en las bases de conversaciones.
  - **De donde salen**: la app las lee de `%APPDATA%\Antigravity\logs\language_server.log` y las guarda en `%APPDATA%\GeminiQuota\monitor_calls.jsonl`, porque Antigravity reescribe el log al reiniciarse.
  - **Como se cuentan**: suman al uso de la cuenta activa como filas "(monitor)". Sus tokens son estimados: caracteres enviados / 4.
  - **Aviso**: mientras el filtro rapido (`sir_flash_lite`) falla en al menos 5 de sus corridas, y en al menos la mitad de ellas, durante los ultimos 10 minutos, el pie muestra un aviso. En ese caso cada paso manda unos 300k caracteres a un modelo mas grande y gasta cuota extra.
- **Cuentas manuales**: `Agregar > Cuenta manual` o `Crear 7 cuentas manuales`; las barras se pueden arrastrar para fijar el porcentaje a mano.
- **Opciones**: `Siempre encima`, `Vista compacta`, `Anclar junto al reloj` y `Ajustes`.
- **Diseno**: tokens de la gama grafito de [unslop](https://github.com/heydamir/unslop) en `src/ui_kit.rs` (todo texto con contraste >= 4.5:1, verificado por test), Segoe UI y esquinas redondeadas de Windows 11.

---
- **Cliente OAuth**: la app no trae ningun cliente OAuth embebido. Usa, en este orden, el que esta guardado en `Opciones > Ajustes`, las variables de entorno `GEMINI_QUOTA_OAUTH_CLIENT_ID` y `GEMINI_QUOTA_OAUTH_CLIENT_SECRET`, o lo detecta solo del `language_server.exe` de tu instalacion de Antigravity, validandolo con la sesion del IDE (hace falta haber iniciado sesion en Antigravity). El cliente detectado se guarda en la configuracion. Si no hay Antigravity, cargalo a mano en Ajustes o con esas variables.

## Compilacion y Ejecucion

```powershell
# Ejecutar en modo desarrollo
cargo run

# Compilar ejecutable optimizado (.exe independiente sin consola)
cargo build --release
```

El ejecutable final se genera en:
`GeminiQuota.exe` (y en `target\release\gemini-quota.exe`)

Los datos y tokens de tus cuentas se guardan localmente en:
`%APPDATA%\GeminiQuota\accounts_config.json`

El historial de cuota se guarda en `%APPDATA%\GeminiQuota\quota_history.jsonl`: una linea JSON (`at`, `account`, `bucket`, `remaining_pct`, `reset_at`) cada vez que cambia el porcentaje restante de un bucket (`gemini-5h`, `gemini-weekly`, `3p-5h`, `3p-weekly`) tras una sincronizacion exitosa. Sirve para calcular cuanta cuota se consumio en cada ventana de 5 h y semanal.

---

## Diagnostico

Si una sincronizacion falla, la cuenta muestra el error y sus barras quedan en `—` (sin datos); nunca se muestra un 100% inventado.

- **"Google ya no acepta el cliente con el que se vinculo esta cuenta"**: la cuenta se vinculo con el cliente OAuth de Gemini CLI, que Google ya no acepta para cuentas individuales. Vuelve a vincularla con `Login Google`; la cuenta existente se actualiza por correo, no se duplica.

Para ver las respuestas crudas de Google y el resultado de sincronizacion de cada cuenta:

```powershell
cargo run -- --diagnose
```

Para comprobar que el panel aparece en pantalla y responde al icono de la bandeja (con cualquier escalado de Windows):

```powershell
cargo build --release
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/tray-smoke.ps1
```

## Licencia

MIT. Ver [LICENSE](LICENSE).
