<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./pi-symbol-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="./pi-symbol-light.svg" />
    <img alt="Open Dash" src="./pi-symbol-light.svg" width="120" />
  </picture>
</p>

<p align="center"><b>Open Dash -- Plataforma de Orquestación de Agentes de IA</b></p>

<p align="center">
    <a href="https://pidash.airepublic.com"><b>En vivo</b></a> •
    <a href="https://airepublic.com/"><b>Sitio web</b></a> •
    <a href="https://airepublic.com/docs"><b>Documentación</b></a> •
    <a href="https://airepublic.com/"><b>Comunidad</b></a> •
    <a href="https://x.com/ai_republic"><b>X</b></a>
</p>

<p align="center">
    <a href="./README.md"><b>English</b></a> •
    <a href="./README.zh-CN.md"><b>简体中文</b></a> •
    <a href="./README.ja.md"><b>日本語</b></a> •
    <a href="./README.pt-BR.md"><b>Português (BR)</b></a> •
    <b>Español</b> •
    <a href="./README.ko.md"><b>한국어</b></a>
</p>

Open Dash es una plataforma de orquestación de agentes de IA de código abierto creada para **As Coding (asynchronous vibe coding)**: un flujo de trabajo en el que defines lo que hay que construir y los agentes de codificación se encargan de la implementación en segundo plano. En lugar de supervisar constantemente las ejecuciones de los agentes y observar cómo se desplazan las terminales, Open Dash te permite centrarte en el trabajo que importa: definir el alcance de las tareas, revisar los resultados y entregar productos.

Pruébalo ahora en **[pidash.airepublic.com](https://pidash.airepublic.com)**: no requiere instalación.

> Open Dash evoluciona cada día. Tus sugerencias, ideas y los errores que reportas nos ayudan enormemente.
> No dudes en abrir una [discusión en GitHub](https://github.com/The-AI-Republic/pi-dash/discussions) o [crear un issue](https://github.com/The-AI-Republic/pi-dash/issues). Leemos todo y respondemos a la mayoría.

## 🌟 Arquitectura

Open Dash se compone de tres componentes principales:

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./images/opendash_diagram_white.png" />
    <source media="(prefers-color-scheme: light)" srcset="./images/opendash_diagram_black.png" />
    <img alt="Open Dash architecture diagram" src="./images/opendash_diagram_black.png" width="358" />
  </picture>
</p>

### Plataforma Open Dash

El centro de orquestación basado en web donde gestionas proyectos, defines tareas y supervisas el progreso de los agentes. Crea elementos de trabajo, organízalos en ciclos y módulos, revisa la salida de los agentes y haz seguimiento de las analíticas, todo desde un único panel. Aquí es donde inviertes tu tiempo en lugar de observar terminales.

### Open Dash CLI y Runner Daemon

Una herramienta de línea de comandos local y un daemon en segundo plano que se ejecutan en tu máquina de desarrollo. La CLI se conecta a la plataforma Open Dash, toma las tareas asignadas, las despacha a tu agente de IA configurado y reporta los resultados. El runner daemon mantiene este ciclo en marcha de forma continua para que no tengas que activar cada tarea manualmente.

### Agente de IA (proporcionado por el usuario)

Open Dash es agnóstico respecto al agente: trae tu propio agente de codificación. Hoy, el runner incluye soporte de primera clase para **Claude Code** y **Codex**; la capa de despacho está diseñada de modo que se puedan integrar agentes adicionales sin cambiar el modelo de orquestación. Tú configuras qué agente invoca el runner; Open Dash se encarga del resto.

## 🚀 Instalación

> **Open Dash Cloud** ya está disponible en
> **[pidash.airepublic.com](https://pidash.airepublic.com)**: regístrate para empezar sin necesidad de ejecutar tu propia infraestructura. ¿Prefieres alojarlo tú mismo? Sigue los pasos a continuación.

### 1. Plataforma Open Dash (autoalojada)

La plataforma es la API en Rust (`rust-api/`, que también ejecuta el worker en segundo plano y el migrador de la base de datos), la aplicación web en React (`apps/web_new/`, que también sirve la administración de la instancia y los espacios públicos) y el servidor en tiempo real (`apps/live/`), detrás de un proxy Caddy. Las tareas en segundo plano se encolan en Postgres, así que no hay broker de mensajes. El backend de Django y los frontends antiguos están congelados y no forman parte de ninguna instalación.

#### Requisitos

- Docker Engine con Compose v2, instalado y en ejecución
- Node.js versión 22+ [versión LTS](https://nodejs.org/en/about/previous-releases) (`setup.sh` instala los paquetes del workspace)
- Postgres v15+, Valkey v7+ (o Redis 7+) y MinIO los arrancan los archivos de Compose; no hay que instalar nada más
- **Memoria**: se recomienda un mínimo de **12 GB de RAM**
  > Ejecutar el proyecto en un sistema con solo 8 GB de RAM puede provocar fallos en la configuración o caídas por falta de memoria (especialmente durante la construcción/arranque de los contenedores de Docker o la instalación de dependencias). Usa entornos en la nube como GitHub Codespaces o amplía la RAM local si es posible.

#### Configuración

1. Clona el repositorio

```bash
git clone https://github.com/The-AI-Republic/pi-dash.git [folder-name]
cd [folder-name]
chmod +x setup.sh
```

2. Ejecuta setup.sh

```bash
./setup.sh
```

`setup.sh` crea `.env` (Postgres, Valkey, MinIO y los puertos del proxy), `rust-api/.env` (la API en Rust, el worker, el migrador y live) y `apps/live/.env` a partir de sus `.env.example`, sin sobrescribir nunca un archivo que ya exista. Genera `SECRET_KEY`, `LIVE_SERVER_SECRET_KEY` y `ASSISTANT_ENCRYPTION_KEY` una sola vez y los conserva al volver a ejecutarlo. Después construye la imagen de Rust y ejecuta el migrador de la base de datos (`pidash-api migrate up`); si la migración falla, setup se detiene y no arranca nada. Por último ejecuta `pnpm install`. Los valores por defecto sirven para una instalación local en el puerto 80. Para usar otro puerto, define `LISTEN_HTTP_PORT` en `.env` y el mismo origen en `WEB_URL` y `CORS_ALLOWED_ORIGINS` de `rust-api/.env` (por ejemplo `http://localhost:8080`).

3. Arranca el stack

```bash
docker compose up -d
```

Esto construye y arranca `web_new`, el `api` y el `worker` en Rust, `live`, el `proxy`, Postgres, Valkey y MinIO. `api` y `worker` solo arrancan cuando el migrador ha terminado. Para actualizar tras traer código nuevo, ejecuta `docker compose run --rm migrator && docker compose up -d --build`.

4. Abre en el navegador http://localhost/god-mode/ y regístrate como administrador de la instancia
5. Abre en el navegador http://localhost e inicia sesión con las mismas credenciales

Para desarrollar con recarga en caliente (`docker-compose-local.yml`: la API en Rust en el puerto 8000 y el servidor de desarrollo de `web_new` en el puerto 3010), consulta [Primeros pasos en local](./docs/wiki/04-getting-started.md).

#### Despliegue en producción

Para despliegues autoalojados reales (no desarrollo local), elige la opción que se ajuste a cuánto quieras gestionar tú mismo:

- **[Imagen Docker All-in-One](./deployments/aio/community/README.md)** — un único contenedor que agrupa todos los servicios de Open Dash, gestionados internamente por `supervisord`. La opción más sencilla: el bundle de compose de la misma carpeta (con su propio Postgres, Valkey y MinIO) o un único `docker run` contra tu propio Postgres, Valkey y almacenamiento compatible con S3. Ideal para demos, homelabs, evaluación y equipos pequeños.
- **[Autoalojamiento con Docker Compose / Swarm](./deployments/cli/community/README.md)** — el stack completo de microservicios (`web_new`, la API, el worker y el migrador en Rust, `live`, el proxy Caddy, además de base de datos, caché y almacenamiento). Más configuración, pero permite escalar y hacer actualizaciones progresivas de cada servicio por separado. Recomendado para cualquier uso más allá de la evaluación.
- **Kubernetes / Helm** — la publicación del chart de Helm está planificada pero aún no disponible; consulta [`deployments/kubernetes/community/README.md`](./deployments/kubernetes/community/README.md).

### 2. Open Dash CLI y Runner Daemon

Instala la CLI en cualquier máquina en la que quieras que los agentes tomen y ejecuten tareas. Plataformas actualmente compatibles:

- **macOS**: Apple Silicon (arm64)
- **macOS**: Intel (x86_64)
- **Linux**: arm64 y x86_64
- **Windows**: x86_64

En macOS y Linux, ejecuta el siguiente comando en la terminal de tu máquina de desarrollo:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/latest/download/pidash-installer.sh | sh
```

En Windows, descarga y ejecuta el instalador MSI:

<https://github.com/The-AI-Republic/pi-dash/releases/latest/download/pidash-x86_64-pc-windows-msvc.msi>

Para fijar una versión específica (o instalar una preliberación), reemplaza `latest` por la etiqueta, por ejemplo `.../releases/download/opendash-v0.1.39/pidash-installer.sh`. Las preliberaciones se excluyen de `/latest/`, por lo que los comandos de una sola línea anteriores siempre sirven la última versión estable. Las recetas completas de fijación de versiones (wrapper, instalador básico, variantes de Windows) están en [`runner/README.md`](./runner/README.md#installing-a-specific-version-pinning--prereleases).

Luego autentica la máquina y registra un runner. El flujo estándar consta de dos comandos:

```bash
# 1. Inicio de sesión basado en navegador con device-code (como `gh auth login` / `stripe login`).
#    Almacena un token de la CLI en ~/.config/pidash/config.toml.
pidash login --url https://your-pidash-instance.com

# 2. Registra este host como runner. Usa el token del paso 1: no
#    hace falta pegar ningún enrollment-token. En el primer runner, instala el
#    servicio del SO (unidad de usuario systemd en Linux, agente launchd en macOS, o una
#    tarea programada por usuario en Windows) e inicia el daemon.
pidash runner add --project <project-id>
```

`pidash login` (alias de `pidash auth login`) solicita añadir un runner en línea cuando todavía no existe ninguno, de modo que una laptop de desarrollo nueva puede incorporarse con un solo comando. Añade más runners más adelante con `pidash runner add --project <other-project-id>`.

El runner daemon se ejecuta en segundo plano, sondea las tareas asignadas, las despacha a tu agente de IA y reporta los resultados a la plataforma.

Comandos útiles:

| Comando         | Descripción                                                                              |
| --------------- | ---------------------------------------------------------------------------------------- |
| `pidash status` | Muestra el estado del servicio y del daemon                                              |
| `pidash tui`    | Abre una interfaz de terminal interactiva para monitorear el daemon                      |
| `pidash doctor` | Ejecuta comprobaciones previas (agente instalado, git configurado, plataforma accesible) |
| `pidash stop`   | Detiene el daemon                                                                        |

Consulta `pidash --help` para ver todos los comandos disponibles.

### 3. Agente de IA (proporcionado por el usuario)

Open Dash no incluye un agente de IA: tú aportas el tuyo. Asegúrate de que la CLI del agente elegido esté instalada y accesible en la máquina que ejecuta la CLI de Open Dash. El runner admite actualmente dos tipos de agente de forma nativa:

- **Claude Code**: instala [`claude`](https://docs.anthropic.com/en/docs/claude-code) y asegúrate de que `claude --version` funcione.
- **Codex**: instala [`codex`](https://github.com/openai/codex) y asegúrate de que `codex --version` funcione.

`pidash doctor` verifica que el agente configurado esté en el `PATH` y que la nube sea accesible antes de ponerte en marcha.

### 4. Skill de Open Dash para el agente de codificación (opcional)

[`skill/`](skill/) empaqueta una skill de agente portátil para que Claude Code o Codex puedan crear, listar, mover e inspeccionar issues de Open Dash directamente desde una sesión de codificación a través de la CLI `pidash`.

```bash
npx @airepublic/pidash-skill-installer           # se instala en Claude Code, Codex o ambos
```

El instalador solicita un destino (predeterminado: todos) ; la skill viene incluida en el paquete npm, así que no requiere clonar nada. Pasa `--all`, `--claude-code` o `--codex` para omitir la solicitud.

Los usuarios de Codex también pueden instalarla mediante el `$skill-installer` integrado desde dentro de una sesión de Codex. Consulta el [README de la skill](skill/README.md) para conocer las variables de entorno alternativas (`CLAUDE_HOME` / `CODEX_HOME`), la ruta de instalación basada en clonación y otras alternativas.

## ⚙️ Construido con

[![React Router](https://img.shields.io/badge/-React%20Router-CA4245?logo=react-router&style=for-the-badge&logoColor=white)](https://reactrouter.com/)
[![Rust](https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Node JS](https://img.shields.io/badge/node.js-339933?style=for-the-badge&logo=Node.js&logoColor=white)](https://nodejs.org/en)

## 📝 Documentación

Explora la [documentación de Open Dash](https://airepublic.com/docs) para conocer sus funciones, configuración y uso.

## ❤️ Comunidad

Únete a la conversación en [GitHub Discussions](https://github.com/The-AI-Republic/pi-dash/discussions), sigue a [@ai_republic](https://x.com/ai_republic) en X, o visita [airepublic.com](https://airepublic.com/) para mantenerte al día. Seguimos un [Código de conducta](./CODE_OF_CONDUCT.md) en todos nuestros canales comunitarios.

No dudes en hacer preguntas, reportar errores, participar en discusiones, compartir ideas, solicitar funciones o mostrar tus proyectos. ¡Nos encantaría saber de ti!

## 🛡️ Seguridad

Si descubres una vulnerabilidad de seguridad en Open Dash, repórtala de forma responsable en lugar de abrir un issue público. Consulta [SECURITY.md](./SECURITY.md) para más información.

Para divulgar cualquier problema de seguridad, escríbenos a [privacy_security@airepublic.com](mailto:privacy_security@airepublic.com).

## 🤝 Contribuir

Hay muchas maneras de contribuir a Open Dash:

- Reporta [errores](https://github.com/The-AI-Republic/pi-dash/issues/new) o envía solicitudes de funciones.
- Revisa la documentación y envía pull requests para mejorarla, ya sea corrigiendo erratas o añadiendo nuevo contenido.
- Muestra tu apoyo votando a favor de las [solicitudes de funciones populares](https://github.com/The-AI-Republic/pi-dash/issues).

Por favor, lee [CONTRIBUTING.md](./CONTRIBUTING.md) para conocer los detalles del proceso de envío de pull requests.

### No lo habríamos logrado sin ti.

<a href="https://github.com/The-AI-Republic/pi-dash/graphs/contributors">
  Nuestros colaboradores de la comunidad
</a>

## Agradecimientos

Open Dash está construido sobre [Plane](https://github.com/makeplane/plane), una herramienta de gestión de proyectos de código abierto. Agradecemos al equipo de Plane y a sus colaboradores por sentar las bases que hicieron posible Open Dash.

## Licencia

Este proyecto está licenciado bajo la [GNU Affero General Public License v3.0](./LICENSE.txt).
