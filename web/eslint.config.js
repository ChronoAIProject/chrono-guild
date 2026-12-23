import js from '@eslint/js'
import a11y from 'eslint-plugin-jsx-a11y'
import hooks from 'eslint-plugin-react-hooks'
import ts from 'typescript-eslint'

export default ts.config(
	{ ignores: ['dist', 'src/api/schema.gen.ts', 'test-results', 'playwright-report'] },
	js.configs.recommended,
	ts.configs.strictTypeChecked,
	hooks.configs.flat.recommended,
	a11y.flatConfigs.strict,
	{
		languageOptions: { parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname } },
		rules: {
			'@typescript-eslint/restrict-template-expressions': ['error', { allowNumber: true }],
			// React takes a handler that returns a promise.
			'@typescript-eslint/no-misused-promises': ['error', { checksVoidReturn: { attributes: false } }],
			// The router stops a page by throwing where to go instead.
			'@typescript-eslint/only-throw-error': 'off',
		},
	},
	{
		files: ['public/*.js', '*.js'],
		extends: [ts.configs.disableTypeChecked],
		languageOptions: { globals: { document: 'readonly', localStorage: 'readonly' } },
	},
)
