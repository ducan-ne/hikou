# This file is compiled into hikou to help with auto setup.

# I recommend using trigger prefixes.
# When you type `: how do I find files older than 3 days?`,
# hikou sees that the buffer starts with the trigger prefix `: ` and sends `how do I find files older than 3 days?` (without the prefix)
# to the agent command configured for that trigger prefix.

# Claude has a --system-prompt flag so we could use that instead of making hikou prepend its system prompt, but for consistency with other agents we'll just prepend the system prompt in hikou.
hikou set-agent-mode \
    --system-prompt "Be concise. Answer with a JSON array of at most 3 items with objects containing: command and description. Command will be a Bash command. " \
    --trigger-prefix ': ' \
    --command 'claude --effort low --print'

# Copilot
hikou set-agent-mode \
    --system-prompt "Be concise. Answer with a JSON array of at most 3 items with objects containing: command and description. Command will be a Bash command. " \
    --trigger-prefix ': ' \
    --command 'copilot --reasoning-effort low --prompt'

# Codex:
hikou set-agent-mode \
    --system-prompt "Be concise. Answer with a JSON array of at most 3 items with objects containing: command and description. Command will be a Bash command. " \
    --trigger-prefix ': ' \
    --command 'codex -a never exec -m GPT-5.1-Codex-Mini --skip-git-repo-check --ephemeral --color always'

# Antigravity:
hikou set-agent-mode \
    --system-prompt "Be concise. Answer with a JSON array of at most 3 items with objects containing: command and description. Command will be a Bash command. " \
    --trigger-prefix ': ' \
    --command 'agy --model "Gemini 3.7 Flash (Low)" --prompt'


# Feel free to add more agent examples!
