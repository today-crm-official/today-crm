# Cursor

1. Добавьте `mcpServers.today-crm` из [примера `mcp.json`](mcp.json) в `.cursor/mcp.json` проекта или
   `~/.cursor/mcp.json` для всех проектов. Подставьте адрес CRM с `/api/mcp`.
2. Перед запуском Cursor загрузите личный ключ MCP в переменную `TODAY_CRM_BEARER`. Запустите Cursor из окружения,
   где она доступна. Например, в macOS или Linux полностью закройте приложение, экспортируйте переменную в терминале и
   откройте проект командой `cursor .`, если команда установлена.
3. В настройках MCP включите `today-crm`, откройте список его инструментов и попросите агента вывести воронки через
   `list_pipelines`.

[Подключение MCP по `mcp.json` в Cursor](https://cursor.com/guides/coding-agent-mcp).
