// prettier-ignore
/** Spanish help content (lazy-loaded on language switch). */
const HELP_ES: Record<string, string> = {
  '/devices': `## Dispositivos

Consulta y gestiona todos los dispositivos de tu red. Los dispositivos en línea están conectados actualmente; los dispositivos sin conexión se han conectado antes pero no están activos ahora.

### Nombre

El nombre de host del dispositivo o un nombre personalizado que le hayas asignado. Haz clic para ver los detalles y configurar el dispositivo.

### Conexión

Cómo se conecta el dispositivo a tu red (Ethernet, Wi-Fi o una VPN entrante).

### Dirección MAC

El identificador de hardware único de la interfaz de red del dispositivo.

### Dirección IP

Las direcciones IPv4 e IPv6 asignadas al dispositivo. Un cliente conectado a través de una VPN entrante muestra la dirección que le asignó la VPN, en la subred propia de la VPN salvo que la lista de clientes de la VPN lo marque como «Dirección antigua».

### Datos y velocidad

Uso de ancho de banda y velocidades de transferencia actuales. Útil para identificar a los usuarios que consumen más red.`,
  '/devices/device': `## Dispositivos

Consulta la información del dispositivo y configura sus ajustes.

### Resumen

Muestra el estado actual del dispositivo, el tipo de conexión, el perfil de seguridad y las direcciones IP. Un icono de candado indica una dirección IPv4 reservada.

### Uso de datos

Muestra el uso histórico de la red para este dispositivo. Usa el desplegable para ver distintos periodos de tiempo. La descarga se muestra en azul y la subida en verde.

### Nombre

Asigna un nombre personalizado para identificar fácilmente este dispositivo. Si se deja vacío, se usará el nombre de host del dispositivo. El marcador de posición muestra el nombre que se aplicará por defecto.

### IP reservada

Reserva una dirección IP para asignar una dirección IPv4 fija que no cambiará entre reinicios. Útil para servidores, impresoras, dispositivos NAS o cualquier cosa a la que necesites acceder mediante una dirección IP constante. Las direcciones IPv6 no se pueden reservar: cada dispositivo elige su propia dirección IPv6, por lo que el router no interviene.

### Permisos

**Permitir el reenvío automático de puertos**: Permite a este dispositivo abrir y renovar sus propios reenvíos de puertos mediante UPnP/PCP (usado por servidores StartOS, consolas de juegos y similares). Desactivado por defecto; los reenvíos activos aparecen en la página de Puertos publicados.

**Permitir publicación de registros DNS**: Permite a este dispositivo publicar nombres DNS para sí mismo en el router, de modo que todos los dispositivos de su red puedan resolverlos (lo usan los servidores StartOS para dominios privados). Desactivado por defecto; los nombres publicados aparecen debajo de la configuración.

**Permitir anuncios de router IPv6**: Permite que este dispositivo anuncie rutas IPv6 a tus otros dispositivos (necesario para routers de borde Thread como un Apple TV, HomePod o Home Assistant). Desactivado de forma predeterminada.

### Olvidar

Elimina un dispositivo sin conexión de tu lista de dispositivos. Se perderá cualquier nombre personalizado o ajuste de IP reservada. Si el dispositivo vuelve a conectarse, aparecerá como un dispositivo nuevo.`,
  '/ethernet': `## Ethernet

Cada puerto asigna un perfil de seguridad a los dispositivos conectados a él, o delega esa elección en un switch gestionado.

### Puerto

El puerto físico: un puerto Ethernet (p. ej., eth0, eth1) o un puerto USB con un adaptador Ethernet USB (p. ej., usb_eth0). Un puerto USB aparece la primera vez que se conecta a él un dispositivo de red y conserva su perfil aunque no haya nada conectado. Cada puerto de un hub USB es un puerto USB propio.

**WAN** marca el puerto que se conecta a tu módem o a la red ascendente. No tiene perfil de seguridad. Solo un puerto puede ser WAN a la vez, y debe ser un puerto Ethernet.

**No conectado** marca un puerto USB sin adaptador conectado. Quítalo con el botón de la papelera; vuelve a aparecer, en el perfil Admin, la próxima vez que se conecte un adaptador.

### Perfil de seguridad

El perfil de seguridad al que se unen los dispositivos conectados al puerto. Cambiarlo desconecta brevemente el puerto, y la mayoría de sus dispositivos se vuelven a conectar en el nuevo perfil en pocos segundos. **Gestionar perfiles** abre la página de perfiles para añadirlos o editarlos.

### Delegar

Delega la elección del perfil en un switch gestionado conectado al puerto. El puerto transporta cada perfil de seguridad como una VLAN etiquetada, y la configuración del propio switch decide a qué perfil pertenece cada uno de sus puertos, así que cualquiera que pueda iniciar sesión en el switch puede acceder a todos los perfiles. El tráfico que llega al puerto sin etiqueta VLAN no obtiene acceso. No disponible en puertos USB.

Un puerto delegado muestra **Switch gestionado**, y su botón **IDs de VLAN** lista el ID de VLAN de cada perfil. Configura el switch con estos IDs.

### Cambiar puerto WAN

Mueve el WAN a otro puerto Ethernet. Esto interrumpe tu conexión a internet y reinicia brevemente la red. Conecta tu módem al nuevo puerto WAN antes de confirmar.`,
  '/ethernet/dialog': `## Cambiar puerto WAN

Selecciona un nuevo puerto Ethernet que sirva como conexión WAN (internet). El puerto WAN actual está preseleccionado.

Cambiar el puerto WAN interrumpirá de inmediato tu conexión a internet y reiniciará brevemente la red. Asegúrate de que tu módem o el cable de la red ascendente esté conectado al nuevo puerto antes de confirmar.`,
  '/inbound': `## VPN entrantes

Los servidores VPN son aplicaciones de software que proporcionan acceso seguro y cifrado a los recursos internos de la red, permitiendo a los clientes crear una conexión entrante a la red de forma segura a través de internet desde cualquier parte del mundo.

### Perfil de seguridad

Muestra los permisos de acceso establecidos para el dispositivo. Gestiona y controla a qué puede acceder el dispositivo en la red mediante un perfil de seguridad o un apagado.

### Puerto

El puerto de red en el que el servidor VPN escucha las conexiones entrantes.

### Subred

El /24 que el router asignó a las direcciones de los clientes de esta VPN, tomado de la parte superior del bloque de red. No se puede cambiar, ya que la configuración de cada cliente lo usa. A una VPN creada antes de que cada VPN tuviera su propia subred se le asigna una cuando se añade o se reemite su primer cliente.`,
  '/inbound/dialog': `## VPN entrantes

### Etiqueta

Un nombre claro y descriptivo para el servidor VPN, como «Servidor VPN de la oficina» o «Servidor VPN de casa», para diferenciarlo de otras conexiones VPN.

### Endpoint

La dirección IP o el nombre de dominio donde los clientes que se conectan a través de internet pueden alcanzar el servidor VPN.

### Perfil de seguridad

El conjunto inicial de derechos de acceso y restricciones asignados a los clientes cuando se conectan al servidor VPN. Selecciona un perfil o un apagado creado previamente, o crea uno nuevo. El perfil queda fijado una vez creado el servidor; para mover una VPN a otro perfil, elimínala y añade una nueva.

### Puerto

El puerto de red en el que el servidor VPN escucha las conexiones entrantes. El puerto habitual usado para WireGuard es 51820.`,
  '/inbound/client': `## VPN entrantes

Gestiona los dispositivos cliente de este servidor VPN.

### Nombre

Un nombre elegido para identificar fácilmente la función del dispositivo cliente.

### Dirección IP

La dirección del dispositivo cliente en la VPN. Los dispositivos marcados como «Dirección antigua» se añadieron antes de que la VPN tuviera su propia subred y usan una dirección de la red del perfil. Reemita la configuración de cualquiera de estos dispositivos que use la VPN estando en casa: hasta entonces, puede perder la conexión con los dispositivos de su red. «Reemitir configuración» lo mueve a la subred de la VPN; después, el dispositivo necesita su nueva configuración.

### Enrutamiento

Muestra el modo de enrutamiento del tráfico del cliente. «Todo el tráfico» enruta todo el tráfico de internet a través del túnel VPN. «Solo LAN» enruta únicamente el tráfico de la red local a través del túnel. Para cambiarlo, elimina el cliente y vuelve a añadirlo con el enrutamiento que quieras.`,
  '/inbound/client/dialog-add': `## VPN entrantes

### Etiqueta

Un nombre claro y descriptivo para el dispositivo cliente, como «Portátil de Juan» o «Teléfono de la oficina», para diferenciarlo de otros dispositivos.

### Dirección IP

La dirección del dispositivo cliente en la subred propia de la VPN. Se sugiere la siguiente dirección libre.

### Clave pública

La clave pública de WireGuard para el dispositivo cliente. Si se deja vacía, se generará automáticamente un par de claves. Introduce una clave pública existente si el dispositivo cliente ya tiene una configurada.

### Enrutar todo el tráfico por el túnel

Cuando está activado, todo el tráfico de internet del cliente se enruta a través del túnel VPN. Cuando está desactivado (la opción predeterminada), solo el tráfico destinado a la red local pasa por el túnel y el cliente usa su propia conexión a internet para todo lo demás.`,
  '/inbound/client/dialog-config': `## Configuración del cliente

La configuración de WireGuard para este dispositivo cliente. Úsala para establecer la conexión VPN en el cliente.

### Archivo

Muestra la configuración como texto. Usa el botón de copiar para copiarla al portapapeles, o el botón de descarga para guardarla como un archivo <code>wireguard.conf</code> que se puede importar directamente en la aplicación de WireGuard.

### QR

Muestra la configuración como un código QR cuando el router ha generado la clave privada del dispositivo. Escanéalo con la aplicación móvil de WireGuard para configurar el dispositivo cliente sin introducir los datos manualmente.`,
  '/inbound/client/dialog-rename': `## Renombrar cliente

### Nombre

Introduce un nuevo nombre para este dispositivo cliente VPN. Usa algo descriptivo, como «Portátil de Juan» o «Teléfono de la oficina», para identificar fácilmente el dispositivo en tu lista de clientes.`,
  '/lan/ipv4': `## LAN – IPv4

### Bloque de red

El bloque de IP privadas /16 para tu red. Cada perfil de seguridad recibe su propia subred /24 dentro de este bloque, y cada VPN entrante otro /24, de la parte superior del bloque, para sus clientes. El bloque admite hasta 256 subredes de 254 dispositivos cada una.

### IP del router

La IP LAN del router es la puerta de enlace de la subred del perfil de seguridad Admin. El bloque de red determina los dos primeros octetos y el campo Subred del perfil Admin determina el tercero. El último octeto conserva su valor.`,
  '/lan/ipv6': `## LAN – IPv6

### IPv6

Cuando está activado, los dispositivos de tu red recibirán direcciones IPv6 mediante SLAAC (Stateless Address Autoconfiguration). Es el método estándar para la asignación de direcciones IPv6.

IPv6 permite que tus dispositivos sean directamente accesibles desde internet sin NAT, lo cual es útil para alojar servicios o aplicaciones entre pares.

### Longitud de prefijo

La longitud de prefijo determina el tamaño del espacio de direcciones IPv6 de tu LAN. Elige un valor de /48 a /64, no más corto que el prefijo delegado por tu proveedor. El resumen muestra ese tamaño como **Prefijo delegado** (**Ninguno** si no hay delegación).

Por ejemplo, con una delegación /56 puedes usar /56, /60 o /64 para tu LAN; con una delegación /64, usa /64. Se recomienda un prefijo /64 para la mayoría de las redes domésticas.`,
  '/outbound': `## VPN salientes

Las VPN salientes enrutan tu tráfico de internet a través de túneles cifrados hacia servidores remotos, mejorando la privacidad y la seguridad.

### ¿Por qué usar VPN salientes?

-   Oculta tu dirección IP a sitios web y servicios
-   Cifra el tráfico en redes no fiables
-   Accede a contenido restringido geográficamente
-   Evita el rastreo por parte del ISP

### Encadenamiento de VPN

Enruta una VPN a través de otra para mayor privacidad. Tu tráfico pasa por varios servidores, lo que dificulta rastrearlo hasta ti. Ten en cuenta que el encadenamiento aumenta la latencia.

### Primeros pasos

Sube un archivo de configuración de WireGuard de tu proveedor de VPN (Mullvad, ProtonVPN, IVPN, etc.) para crear un nuevo cliente VPN.`,
  '/outbound/vpn': `## VPN salientes

<details><summary>Etiqueta</summary> Un nombre amigable para identificar esta conexión VPN. Usa algo descriptivo como «Mullvad Suecia» o «VPN del trabajo». </details> <details><summary>Se conecta a través de</summary> Cómo llega esta VPN a su propio servidor VPN:<ul><li><b>Internet:</b> Directamente por internet.</li><li><b>Otra VPN:</b> A través del túnel de la otra VPN, para mayor privacidad. Tu tráfico se cifra varias veces y pasa por varios servidores; luego sale a internet desde el servidor de esta VPN.</li></ul><b>Nota:</b> Encadenar VPN aumenta la latencia y puede reducir las velocidades. </details> <details><summary>DNS</summary> Los servidores DNS que usan los perfiles enrutados por esta VPN cuando heredan el DNS del sistema. Sus consultas siempre van por el túnel, y si estos servidores fallan, las búsquedas fallan en lugar de ir a otros servidores.<ul><li>Al menos un servidor debe estar activado.</li><li>Al quitar el último servidor, 1.1.1.1 de Cloudflare por DoT ocupa su lugar, o su dirección IPv6 2606:4700:4700::1111 cuando el túnel no tiene dirección IPv4.</li><li>El método, el ajuste de DNSSEC y la configuración de cada servidor funcionan como en Configuración de WAN › DNS.</li></ul> </details> <details><summary>Ruta de conexión</summary> Muestra los túneles cifrados por los que viaja tu tráfico hasta internet. Cada túnel empieza en el router y termina en su servidor VPN. Cuando esta VPN se conecta a través de otra, su túnel va dentro del de la otra: el servidor de esa VPN abre el túnel exterior y pasa el interior al servidor de esta VPN, desde donde tu tráfico sale a internet.</details>`,
  '/outbound/dialog': `## VPN salientes

Los clientes VPN crean una conexión saliente a un servidor VPN, permitiendo a los dispositivos enviar y recibir datos como si estuvieran conectados directamente a la red privada. Enmascara tu dirección IP, sortea restricciones geográficas y protege los datos sensibles en redes Wi-Fi públicas.

### Etiqueta

Un nombre claro y descriptivo para la conexión VPN, como «Mullvad Suecia» o «VPN del trabajo», para diferenciarla fácilmente de otras conexiones.

### Configuración de WireGuard

Pega la configuración de WireGuard de tu proveedor de VPN o suelta su archivo **.conf** en el diálogo. Puedes editar la configuración antes de añadir la VPN. La configuración contiene la dirección del servidor, las claves y los ajustes de conexión necesarios para establecer el túnel. La mayoría de los proveedores (Mullvad, ProtonVPN, IVPN, etc.) ofrecen descargas de archivos de configuración de WireGuard desde su sitio web o aplicación.

Cuando los **AllowedIPs** de la configuración dejan fuera parte de Internet, el diálogo advierte que los perfiles enrutados a través de esta VPN no pueden llegar al resto de Internet. **Permitir llegar a cualquier dirección a través de esta VPN** establece **AllowedIPs** en \`0.0.0.0/0\` y \`::/0\`, y conserva solo las familias de direcciones para las que el túnel tiene una dirección. Al desmarcar la casilla, el diálogo restaura los **AllowedIPs** originales.

### Se conecta a través de

Cómo llega esta VPN a su propio servidor VPN: directamente por internet o a través del túnel de otra VPN.

### DNS

Los servidores DNS que usan los perfiles enrutados por esta VPN cuando heredan el DNS del sistema. Sus consultas siempre van por el túnel, y si estos servidores fallan, las búsquedas fallan en lugar de ir a otros servidores.

-   Los servidores DNS que nombra la línea \`DNS =\` del archivo de configuración llenan la lista como servidores DNS sin cifrar. Puede editarlos, añadir servidores y quitar servidores, como en Configuración de WAN › DNS.
-   El método y la configuración de cada servidor funcionan como en Configuración de WAN › DNS.
-   **DNSSEC:** Si el router comprueba las firmas de las respuestas de estos servidores, y qué hace cuando una comprobación falla:

    -   **No comprobar:** Las respuestas pasan sin comprobar. Los dispositivos que comprueban DNSSEC por sí mismos siguen recibiendo las firmas que necesitan.
    -   **Comprobar sin bloquear:** El router comprueba cada respuesta. Una respuesta que no supera la comprobación llega igualmente al dispositivo, pero sin la marca que indica que se autenticó, y el router anota el fallo en su registro. Use este modo para saber qué dominios bloquearía «Exigir» antes de activar «Exigir».
    -   **Exigir:** El router comprueba cada respuesta y bloquea la respuesta que no supera la comprobación o que no puede comprobar, de modo que el dispositivo recibe un error en lugar de una dirección que podría estar falsificada. Un dominio cuyas firmas están rotas no se puede alcanzar hasta que su propietario las corrija.

    La comprobación empieza cuando el reloj del router se ha sincronizado.
-   Cuando el archivo de configuración no nombra ninguno, o quita el último servidor, 1.1.1.1 de Cloudflare por DoT llena la lista, o su dirección IPv6 2606:4700:4700::1111 cuando el túnel no tiene dirección IPv4.
-   **Añadir VPN** requiere al menos un servidor activado.`,
  '/profiles': `## Perfiles

Los perfiles de seguridad definen segmentos de red con permisos aislados. Cada perfil controla el acceso a internet y la comunicación con otros perfiles de tu red local.

### Nombre

Un nombre descriptivo para el perfil de seguridad, como «Invitados» o «Dispositivos IoT».

### DNS

Qué servidores DNS usan los dispositivos de este perfil: los del sistema («Sistema»), los servidores personalizados del propio perfil («Personalizado») o, cuando se enruta a través de una VPN, los de la VPN («VPN»).

### Saliente

Cómo alcanza internet el tráfico de este perfil: directamente («Directo») o a través de uno de tus clientes VPN (mostrado por su nombre).

### Acceso LAN

Con qué otros perfiles puede comunicarse este perfil en la red local: con todos, solo con el suyo propio, o con una lista blanca elegida.

### Acceso WAN

Si los dispositivos de este perfil tienen acceso a internet, opcionalmente restringido por una lista blanca o lista negra de direcciones IP o rangos CIDR.`,
  '/profiles/dialog': `## Perfiles

Los perfiles de seguridad definen segmentos de red con permisos aislados. Cada perfil controla el acceso a internet y la comunicación con otros perfiles de tu red local.

### Nombre

Un nombre descriptivo para el perfil de seguridad, como «Invitados» o «Dispositivos IoT».

### Subred

El tercer octeto de la subred IPv4 de este perfil, compartida por sus dispositivos Ethernet y Wi-Fi. Por ejemplo, un valor de 2 crea la subred 192.168.2.0/24. No puede ser la subred de otro perfil ni una reservada para los clientes de una VPN entrante.

### Subred de la VPN entrante

Se muestra cuando el perfil tiene una VPN entrante: el /24 del que sus clientes VPN obtienen sus direcciones. El router la asigna y no se puede cambiar, ya que la configuración de cada cliente la usa.

### Acceso LAN

Controla con qué otros perfiles puede comunicarse este perfil en la red local. Elige «Todos» para acceso completo, «Mismo perfil» para aislamiento, o «Lista blanca» para seleccionar perfiles individuales.

### Incluir automáticamente los nuevos perfiles en la lista blanca

Cuando el acceso LAN está configurado como «Lista blanca», activar esta opción concede también acceso a cualquier perfil creado en el futuro: útil para perfiles de administrador que deben alcanzar todos los segmentos de la red.

### Enrutamiento saliente

Elige cómo alcanza internet el tráfico de este perfil. Selecciona «Directo» para acceso normal a internet, o «VPN» para enrutar todo el tráfico del perfil a través de uno de tus clientes VPN.

### Acceso WAN

Si los dispositivos de este perfil tienen acceso a internet. Usa «Lista blanca» o «Lista negra» para restringir el acceso a direcciones IP o rangos CIDR específicos, o «Ninguno» para bloquear internet por completo.

### Programación de apagados

Horarios designados en los que se bloquea el acceso WAN (internet) para los dispositivos de este perfil. Fuera de estas franjas se aplican las reglas normales de acceso WAN del perfil. Por ejemplo, un perfil «Niños» podría bloquear el acceso WAN a las 19:00 en noches de colegio y a las 21:00 los fines de semana, mientras que un perfil «Admin» conserva acceso completo 24/7.

Esta sección se desactiva cuando el acceso WAN está configurado como «Ninguno»: ya que internet está bloqueado en todo momento, no hay nada que programar. Las franjas que hayas configurado se conservan y vuelven a aplicarse si reactivas el acceso WAN.

### DNS

**Heredar del sistema** usa lo primero de lo siguiente que corresponda:

-   **Un perfil que se enruta directamente** usa el DNS del sistema de Configuración de WAN › DNS: los servidores de su ISP, que la WAN obtiene por DHCP, o los servidores personalizados que allí se indican.
-   **Un perfil que se enruta por una VPN** usa los servidores DNS de la VPN, que se configuran en la página de la VPN en VPN salientes. Sus consultas siempre van por el túnel, así que nunca llegan a los servidores de su ISP, y si los servidores de la VPN fallan, las búsquedas fallan en lugar de ir a otros servidores.

**Personalizado** da a este perfil su propia lista de servidores, que usa en lugar de los del sistema y los de la VPN. Un perfil que se enruta por una VPN los alcanza a través del túnel.

-   **Método:** **El más rápido** pregunta a todos los servidores activados a la vez y usa la primera respuesta. **En orden** pregunta a un servidor cada vez, desde el principio de la lista, y pasa al siguiente cuando un servidor falla o se agota su tiempo de espera. **Aleatorio** pregunta a un servidor cada vez, como En orden, en un nuevo orden aleatorio para cada consulta.
-   **Servidores DNS:** Elija **Añadir servidor DNS** para añadir los servidores de un proveedor, un servidor DNSCrypt o un servidor propio. Arrastre un servidor para cambiar su lugar en la lista, o desactive un servidor para conservarlo sin usarlo. El protocolo, el nombre del certificado, la ruta, los relés y el tiempo de espera de cada servidor funcionan como en Configuración de WAN › DNS.
-   **DNSSEC:** Si el router comprueba las firmas de las respuestas de este perfil, y qué hace cuando la comprobación falla:

    -   **No comprobar:** Las respuestas pasan sin comprobar. Los dispositivos que comprueban DNSSEC por sí mismos siguen recibiendo las firmas que necesitan.
    -   **Comprobar sin bloquear:** El router comprueba cada respuesta. Una respuesta que no supera la comprobación llega igualmente al dispositivo, pero sin la marca que indica que se autenticó, y el router anota el fallo en su registro. Use este modo para saber qué dominios bloquearía «Exigir» antes de activar «Exigir».
    -   **Exigir:** El router comprueba cada respuesta y bloquea la respuesta que no supera la comprobación o que no puede comprobar, de modo que el dispositivo recibe un error en lugar de una dirección que podría estar falsificada. Un dominio cuyas firmas están rotas no se puede alcanzar hasta que su propietario las corrija.

    Un perfil que hereda su DNS del sistema usa el ajuste de DNSSEC de la lista del sistema o de la lista de su VPN.`,
  '/profiles/blackout': `## Perfiles – Apagados

Un apagado bloquea el acceso WAN (internet) para todos los dispositivos de este perfil durante el periodo de tiempo especificado. Las reglas normales de acceso WAN del perfil se aplican fuera de los apagados.

### Franja horaria

Las horas de inicio y fin del periodo de apagado. El acceso WAN se bloqueará entre estas horas en los días seleccionados. La hora de fin debe ser posterior a la hora de inicio.

### Días

Selecciona qué días de la semana debe estar activo el apagado.`,
  '/profiles/schedule': `### Programación de apagados

Horarios designados en los que se bloquea el acceso WAN (internet) para los dispositivos de este perfil. Fuera de estas franjas se aplican las reglas normales de acceso WAN del perfil. Por ejemplo, un perfil «Niños» podría bloquear el acceso WAN a las 19:00 en noches de colegio y a las 21:00 los fines de semana, mientras que un perfil «Admin» conserva acceso completo 24/7.

Haz clic en + para añadir una franja, haz doble clic en una franja existente para editarla o eliminarla, o arrastra sus controladores para redimensionarla en el sitio.`,
  '/published-ports': `## Puertos publicados

### Puertos publicados

Haz que determinados puertos de un dispositivo sean accesibles desde internet. El tráfico procedente de internet en el puerto especificado se reenviará al dispositivo seleccionado.

### Etiqueta

Un nombre descriptivo que te ayude a identificar esta regla, como «Home Assistant» o «Servidor de Minecraft».

### Dispositivo

Al dispositivo que selecciones se le asignará una dirección IPv4 estable para garantizar que la regla de reenvío de puertos siempre alcance el dispositivo previsto. Las direcciones IPv6 suelen ser estables mediante SLAAC.

### Puerto

El puerto o rango de puertos del dispositivo que se va a exponer. Por ejemplo, «443» para un solo puerto o «27015-27030» para un rango.

### Protocolo

Elige TCP para la mayoría de los servicios (web, SSH, etc.), UDP para juegos o VoIP, o ambos si el servicio lo requiere.

### Origen

Limita quién puede conectarse especificando una dirección IP o un rango CIDR. Usa «Cualquiera» para permitir conexiones desde cualquier lugar de internet.

### Endpoints

Las direcciones públicas donde se puede alcanzar este puerto. Los endpoints IPv4 usan NAT para reenviar el tráfico, mientras que IPv6 abre el firewall directamente al dispositivo.`,
  '/published-ports/dialog': `## Puertos publicados

Haz que determinados puertos de un dispositivo sean accesibles desde internet. El tráfico procedente de internet en el puerto especificado se reenviará al dispositivo seleccionado.

### Etiqueta

Un nombre descriptivo que te ayude a identificar esta regla, como «Home Assistant» o «Servidor de Minecraft».

### Dispositivo

El dispositivo al que reenviar el tráfico. Al dispositivo seleccionado se le asignará una dirección IPv4 estable para garantizar que la regla siempre alcance el dispositivo previsto.

### Puerto

El puerto o rango de puertos del dispositivo que se va a exponer. Por ejemplo, «443» para un solo puerto o «27015-27030» para un rango.

### Protocolo

Elige TCP para la mayoría de los servicios (web, SSH, etc.), UDP para juegos o VoIP, o ambos si el servicio lo requiere.

### Origen

Limita quién puede conectarse especificando una dirección IP o un rango CIDR. Usa «Cualquiera» para permitir conexiones desde cualquier lugar de internet.

### Versión de IP

Elige en qué versiones de IP publicar. IPv4 usa NAT para reenviar el tráfico, mientras que IPv6 abre el firewall directamente al dispositivo. Como cada dispositivo elige su propia dirección IPv6, una regla IPv6 sigue automáticamente la dirección actual del dispositivo — el router reajusta la regla cuando el dispositivo elige una nueva dirección o tu ISP rota el prefijo IPv6.

### Puerto externo

El número de puerto visible para el mundo exterior. Usa «Igual que el dispositivo» para mantenerlo idéntico, o especifica un puerto distinto para el acceso externo.`,
  '/wan/ipv4': `## WAN – IPv4

### Dirección IP

-   **DHCP:** Tu ISP asigna automáticamente una dirección IP a tu router. Es la configuración más habitual.
-   **PPPoE:** Usado por algunos proveedores de DSL. Requiere un nombre de usuario y una contraseña de tu ISP.
-   **Static:** Configura manualmente una dirección IP fija. Úsalo solo si tu ISP te ha asignado una IP estática.`,
  '/wan/ipv6': `## WAN – IPv6

### Dirección IP

-   **SLAAC:** Configuración automática de IPv6. La opción más habitual si tu ISP admite IPv6.
-   **DHCPv6:** El ISP asigna la dirección IPv6 mediante DHCP. Úsalo si SLAAC no funciona con tu ISP.
-   **Static:** Configura manualmente una dirección IPv6 fija asignada por tu ISP.
-   **6RD:** Tuneliza IPv6 sobre una conexión IPv4. Requiere los detalles de configuración de tu ISP.
-   **Disabled:** Deshabilita IPv6 en la interfaz WAN.

### Prefijo IPv6

Para SLAAC y DHCPv6, el prefijo especifica la longitud de prefijo solicitada para la delegación de prefijos (p. ej., /48, /56, /64). Déjalo vacío para que tu ISP decida automáticamente.

### DNS

DNS (Domain Name System) traduce los nombres de dominio a direcciones IP.

-   **Obtener del ISP:** Usa los servidores DNS proporcionados automáticamente por tu ISP.
-   **Custom:** Especifica tus propios servidores DNS. Se admiten tanto direcciones IPv4 como IPv6.`,
  '/wan/mac-address': `## WAN – Dirección MAC

### Dirección MAC

La dirección MAC identifica tu router ante tu ISP. Algunos ISP vinculan el servicio a una dirección MAC específica.

-   **Router:** Usa la dirección MAC integrada del router.
-   **Custom:** Clona la dirección MAC de un dispositivo anterior. Útil si tu ISP ha vinculado el servicio a la dirección MAC de tu antiguo router o módem.`,
  '/wan/dns': `## WAN – DNS

### DNS

DNS (Sistema de Nombres de Dominio) traduce nombres de dominio a direcciones IP.

-   **Obtener del ISP:** Usar los servidores DNS que su ISP proporciona automáticamente.
-   **Personalizado:** Usar su propia lista de servidores DNS.

### Método

-   **El más rápido:** Preguntar a todos los servidores activados a la vez y usar la primera respuesta.
-   **En orden:** Preguntar a un servidor cada vez, desde el principio de la lista, y pasar al siguiente cuando un servidor falla o se agota su tiempo de espera.
-   **Aleatorio:** Preguntar a un servidor cada vez, como En orden, en un nuevo orden aleatorio para cada consulta.

### Servidores DNS

Elija **Añadir servidor DNS** para añadir los servidores de Cloudflare, Google, Quad9, OpenDNS, AdGuard DNS, DNS.SB, Control D, DNS4EU, Mullvad o LibreDNS, o un servidor propio. Arrastre un servidor para cambiar su lugar en la lista, o desactive un servidor para conservarlo sin usarlo.

-   **Protocolo:** El DNS **sin cifrar** no está cifrado. **DoT** (DNS sobre TLS) y **DoH** (DNS sobre HTTPS) cifran cada consulta, de modo que otros en el camino no pueden leerla ni cambiarla. Al cambiar el protocolo del servidor de un proveedor, pasa al servidor de ese proveedor para el nuevo protocolo.
-   **DNSCrypt:** Cifra y firma cada consulta con las claves propias del servidor. Elija un servidor de la lista pública firmada de DNSCrypt, que se incluye con el firmware, o pegue el sello \`sdns://\` de un servidor.
-   **Relés:** Con un servidor DNSCrypt, **Desactivado** consulta al servidor directamente. **Automático** envía cada consulta a través de un relé de la lista de relés de DNSCrypt, de modo que el servidor nunca ve su dirección. **Elegidos** usa solo los relés que usted elija. No todos los servidores DNSCrypt aceptan consultas a través de relés.
-   **Nombre del certificado:** El nombre que debe llevar el certificado de un servidor cifrado. Si se deja vacío, el certificado debe llevar la dirección del servidor.
-   **Ruta:** La ruta de las consultas DoH. Si se deja vacía, es \`/dns-query\`.
-   **Tiempo de espera (ms):** Cuánto esperar al servidor antes de desistir.

### DNSSEC

DNSSEC permite que el propietario de un dominio firme sus registros DNS, de modo que el router puede comprobar que una respuesta es la que publicó el propietario. Muchos dominios no están firmados, y sus respuestas nunca se bloquean.

-   **No comprobar:** Las respuestas pasan sin comprobar. Los dispositivos que comprueban DNSSEC por sí mismos siguen recibiendo las firmas que necesitan.
-   **Comprobar sin bloquear:** El router comprueba cada respuesta. Una respuesta que no supera la comprobación llega igualmente al dispositivo, pero sin la marca que indica que se autenticó, y el router anota el fallo en su registro. Use este modo para saber qué dominios bloquearía «Exigir» antes de activar «Exigir».
-   **Exigir:** El router comprueba cada respuesta y bloquea la respuesta que no supera la comprobación o que no puede comprobar, de modo que el dispositivo recibe un error en lugar de una dirección que podría estar falsificada. Un dominio cuyas firmas están rotas no se puede alcanzar hasta que su propietario las corrija.

La comprobación empieza cuando el reloj del router se ha sincronizado, porque las firmas solo son válidas entre unas fechas fijadas. La comprobación también pide a los servidores las claves del dominio, así que la primera consulta de un dominio firmado tarda un poco más. Un servidor que descarta los registros DNSSEC hace que todas las consultas fallen con «Exigir», incluidas las de dominios sin firmar, porque el router no puede demostrar entonces que un dominio no está firmado. Un dispositivo que pide respuestas sin comprobar, como permite DNSSEC, las recibe en todos los modos.`,
  '/wan/dynamic-dns': `## WAN – DNS dinámico

### DNS dinámico

DDNS asigna tu dirección IP cambiante a un nombre de dominio fijo, permitiéndote acceder a tu red de forma remota sin conocer tu IP actual.

Requiere una cuenta con un proveedor compatible. Introduce las credenciales y el nombre de host de tu proveedor de DDNS.`,
  '/settings/activity': `## Ajustes – Actividad

Consulta los intentos de inicio de sesión recientes y los eventos de seguridad. Vigila la actividad sospechosa y elimina las entradas antiguas según sea necesario.`,
  '/settings/advanced': `## Ajustes – Registros

Opciones avanzadas para usuarios expertos. LuCI proporciona acceso directo a la configuración de OpenWRT. Los diagnósticos de soporte ayudan a solucionar problemas. El restablecimiento de fábrica restaura los ajustes predeterminados.`,
  '/settings/backup': `## Ajustes – Copia de seguridad

### Crear copia de seguridad

Descarga una copia de seguridad de todos los ajustes del router, incluidos los perfiles de seguridad, la configuración de WiFi, los certificados SSL y las preferencias del sistema. La copia de seguridad se cifra con tu contraseña de administrador. Guarda el archivo de copia de seguridad en un lugar seguro.

### Restaurar copia de seguridad

Sube un archivo de copia de seguridad creado previamente para restaurar todos los ajustes. Introduce la contraseña de administrador vigente cuando se creó la copia de seguridad. El router se reiniciará tras la restauración y se sobrescribirán todos los ajustes actuales.`,
  '/settings/general': `## Ajustes – General

<details><summary>Preferencias</summary> Preferencias generales para la interfaz de usuario y el comportamiento del router.<h3>Tema</h3>Elige entre tema oscuro o claro, o mantén la configuración de tu sistema aplicada a la interfaz.<h3>Idioma</h3>Configura el idioma preferido para la interfaz de usuario del router. Este ajuste afecta al idioma mostrado en todos los menús, opciones y demás elementos de texto dentro de la interfaz web del router.<h3>Zona horaria</h3>Establece la zona horaria local del router. Afecta a los eventos programados como los apagados de WAN y las programaciones de apagado de WiFi. </details> <details><summary>Acceso remoto</summary> Habilita el acceso remoto para gestionar los ajustes y configuraciones del router desde fuera de la red local.<ul><li><b>Cuando esté detrás de NAT</b> (Network Address Translation): Permite el acceso remoto solo cuando el router forma parte de una red privada que usa NAT. NAT se usa habitualmente en redes domésticas y de pequeñas empresas donde varios dispositivos comparten una única dirección IP pública.</li><li><b>Nunca:</b> Deshabilita por completo el acceso remoto. Adecuado para entornos donde la seguridad es primordial, como en redes muy sensibles o aisladas.</li><li><b>Siempre:</b> Habilita el acceso remoto en todo momento. Ideal para entornos donde es necesaria una gestión remota continua, como en una red empresarial donde los administradores de TI necesitan mantener acceso constante al router para supervisión y actualizaciones.</li></ul></details><details><summary>Seguridad</summary> Descarga tu certificado Root CA para confiar en las conexiones HTTPS desde dispositivos adicionales. Instalar este certificado permite a los navegadores y aplicaciones verificar la identidad del router sin advertencias de seguridad. </details> <details><summary>Actualizaciones</summary> Cuando haya una actualización disponible, aparecerá un aviso en la parte superior de esta página. Puedes consultar las notas de la versión antes de actualizar. El router experimentará una breve interrupción durante el proceso de actualización.</details>`,
  '/settings/logs': `## Ajustes – Registros

Los registros recopilan los eventos del sistema y ayudan a diagnosticar problemas. Útiles para la solución de problemas y las consultas de soporte.`,
  '/settings/password': `## Ajustes – Contraseña

Cambia la contraseña de administrador del router. Mejora la seguridad protegiendo los ajustes del router y evitando el acceso no autorizado. Establece una contraseña fuerte y única.`,
  '/settings/ssh-keys': `## Ajustes – Claves SSH

Las claves SSH permiten una autenticación segura y sin contraseña en tu router. Añade claves públicas para los usuarios que necesiten acceso SSH.`,
  '/settings/ssh-keys/dialog': `## Ajustes – Claves SSH

Las claves SSH permiten una autenticación segura y sin contraseña en tu router. Añade la clave pública de un usuario que necesite acceso SSH.

### Clave pública

Pega la cadena completa de la clave pública, incluyendo el prefijo del algoritmo y los datos de la clave. Los formatos admitidos incluyen ssh-ed25519, ssh-rsa y ecdsa-sha2-nistp256/384/521.`,
  '/wifi/blackout-schedule': `## Wi-Fi – Programación de apagados

Especifica horarios designados en los que el WiFi se deshabilitará, evitando que cualquier dispositivo se conecte a él. Esta función se usa a menudo para restringir el acceso a internet durante periodos específicos con diversos fines, como reducir distracciones, hacer cumplir rutinas de hora de dormir o reforzar la seguridad de la red en horas no laborables.

**Haz doble clic en los intervalos existentes para editarlos o eliminarlos**

Arrastra los intervalos existentes para editarlos en el sitio.`,
  '/wifi/blackout-schedule/dialog': `## Wi-Fi – Programación de apagados

Un apagado deshabilita el WiFi durante el periodo de tiempo especificado, evitando que cualquier dispositivo se conecte. Útil para reducir distracciones, hacer cumplir rutinas de hora de dormir o reforzar la seguridad de la red en horas no laborables.

### Franja horaria

Las horas de inicio y fin del periodo de apagado. El WiFi se deshabilitará entre estas horas en los días seleccionados. La hora de fin debe ser posterior a la hora de inicio.

### Días

Selecciona qué días de la semana debe estar activo el apagado.`,
  '/wifi/passwords': `## Wi-Fi – Contraseñas

Gestiona las contraseñas de la red inalámbrica. Todas las contraseñas conectan a la misma red Wi-Fi, cuyo nombre se define en Wi-Fi › Ajustes. La contraseña con la que se conecta un dispositivo decide su perfil de seguridad.

### Perfil de seguridad

Controla a qué puede acceder el dispositivo conectado en la red. Asigna un perfil de seguridad para limitar o conceder acceso a recursos específicos.`,
  '/wifi/passwords/dialog': `## Wi-Fi – Contraseñas

Todas las contraseñas conectan a la misma red Wi-Fi, cuyo nombre se define en Wi-Fi › Ajustes. La contraseña con la que se conecta un dispositivo decide su perfil de seguridad.

### Etiqueta

Un nombre descriptivo para esta contraseña, como «Casa» o «Red de invitados». Solo aparece en esta interfaz; los dispositivos nunca lo ven.

### Contraseña

La contraseña que usarán los dispositivos para conectarse. Debe tener al menos 8 caracteres. Usa el botón de generar para crear una contraseña aleatoria fuerte. Cambiar una contraseña puede desconectar brevemente todos los dispositivos Wi-Fi. Los dispositivos que usan la contraseña anterior deben volver a conectarse con la nueva.

### Perfil de seguridad

Controla a qué puede acceder el dispositivo conectado en la red. Asigna un perfil de seguridad para limitar o conceder acceso a recursos específicos.`,
  '/wifi/settings': `## Wi-Fi – Ajustes

### País

El país cuya normativa Wi-Fi sigue el router. Determina qué canales puede usar cada banda y cuánta potencia de transmisión está permitida. Hasta que se seleccione un país, el router funciona con un subconjunto conservador válido en todo el mundo: canales 1–11 en 2,4 GHz y canales 36–48 en 5 GHz con potencia reducida. Cambiar el país restablece la selección de canales a Auto y reduce a 80 MHz un ancho de canal superior a 80 MHz. Elija el país en el que el router está físicamente ubicado.

### Habilitar Wi-Fi

Enciende o apaga la radio inalámbrica. Cuando está deshabilitada, ningún dispositivo puede conectarse por Wi-Fi.

### SSID

El SSID (Service Set Identifier) es el nombre de tu red WiFi. Identifica tu red ante los dispositivos, permitiéndoles encontrarla y conectarse a ella.

### Difusión

Difundir el SSID hace que la red sea detectable por los dispositivos que buscan conexiones inalámbricas. Deshabilitar la difusión oculta la red de los usuarios ocasionales, añadiendo una capa de seguridad.

### Banda de frecuencia

La banda de frecuencia en la que opera tu WiFi. 2,4 GHz ofrece mejor alcance, mientras que 5 GHz ofrece mayores velocidades. Elige «Ambas» para habilitar el funcionamiento de doble banda.

### Difundir por separado

Cuando se usan ambas bandas de frecuencia, esta opción crea SSID separados para 2,4 GHz y 5 GHz (p. ej., «MiRed» y «MiRed-5G»). Útil si quieres controlar explícitamente a qué banda se conecta un dispositivo.

### Canales

Canales específicos dentro de cada banda de frecuencia. Selecciona «Auto» para que el router elija el mejor canal, o elige un canal específico para evitar interferencias de redes vecinas. «Auto» omite los canales con detección de radar (DFS). Puedes elegir uno manualmente, pero entonces la red de 5 GHz tarda un minuto o más en aparecer cada vez que el router se inicia, mientras escucha en busca de radares.

### Ancho de canal

Cuánta parte de la banda ocupa cada red. Los canales más anchos son más rápidos, pero se solapan con más redes vecinas y llegan algo menos lejos. Cada lista muestra los anchos que el canal seleccionado puede usar en el país seleccionado. En 2,4 GHz, una red de 40 MHz arranca en 20 MHz si una red vecina se solapa con ella.`,
}

export default HELP_ES
