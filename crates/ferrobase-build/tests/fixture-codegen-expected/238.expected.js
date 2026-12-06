import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { Double, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type AndroidProgressBarNativeProps = Readonly<{
  ...ViewProps,
  styleAttr?: string,
  typeAttr?: string,
  indeterminate: boolean,
  progress?: WithDefault<Double, 0>,
  animating?: WithDefault<boolean, true>,
  color?: ?ColorValue,
  testID?: WithDefault<string, ''>,
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'AndroidProgressBar';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "AndroidProgressBar",
  validAttributes: {
    styleAttr: true,
    typeAttr: true,
    indeterminate: true,
    progress: true,
    animating: true,
    color: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    testID: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
