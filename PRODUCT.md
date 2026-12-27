# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack
Delegada: aplicación de escritorio en Rust (Tauri 2 + sqlx) con interfaz Preact empaquetada con esbuild. Elegida porque la interfaz pedida depende de tipografía, editor SQL y rejilla de datos ricos.

## Users
Axel, y quien administre bases MySQL, PostgreSQL y SQLite desde Windows. (Inferido del encargo.)

## Product Purpose
Explorar, consultar y modificar bases de datos con la utilidad diaria de HeidiSQL y un diseño moderno.

## Capabilities and Constraints
- Conexiones guardadas; contraseñas en el almacén de credenciales del sistema, nunca en el archivo de conexiones.
- Las ediciones de filas se acumulan y se guardan en una sola transacción.
- Todo cambio de estructura muestra su SQL antes de ejecutarse.
- Incluye rutinas, triggers, eventos y vistas; procesos del servidor; usuarios y permisos; búsqueda en toda la base.
- Fuera de esta versión: variables del servidor, gráficas, datos de prueba, avisos de actualización, más motores y escribir en bases Isar, que solo se consultan.

## Brand Commitments
- Lenguaje visual de la aplicación de escritorio de Claude (petición explícita): neutros, barra superior con las acciones, barra lateral con el árbol, claro y oscuro. Sin logotipo ni nombre de Anthropic.
- Nombre: Beavon. Interfaz en español.

## Product Principles
- Los datos mandan; el marco se aparta.
- Nada destructivo sin que se vea antes qué va a pasar.
- Los tres motores se comportan igual hasta donde el motor lo permite.
