# Claude Desktop

## Удалённый коннектор

Если в настройках Claude есть «Коннекторы → Добавить пользовательский коннектор» и способ входа «API key», укажите:

- URL — `https://crm.example.test/api/mcp`.
- Режим передачи — `Authorization: Bearer`. Вставьте только личный ключ MCP: Claude добавит `Bearer` сам.

Подключайте личный ключ к коннектору, доступному только вам. Для подключения из облака Claude адрес CRM должен быть
доступен сервису Claude по HTTPS.

[Подключение удалённых коннекторов Claude](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp).
