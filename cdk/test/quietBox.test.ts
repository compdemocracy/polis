import { App } from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';
import { QuietBoxStack } from '../quietBox';

const stack = new QuietBoxStack(new App(), 'QuietTest', { env: { region: 'us-east-1' } });
const template = Template.fromStack(stack);
function properties(type: string, id?: string) {
  const matches = Object.entries(template.findResources(type)).filter(([key]) => !id || key.startsWith(id)).map(([, r]) => r);
  expect(matches).toHaveLength(1);
  return matches[0].Properties;
}

test('only a fixed private arm64 template is provisioned at deploy', () => {
  for (const type of ['Instance', 'EC2Fleet', 'NatGateway', 'EIP']) {
    template.resourceCountIs('AWS::EC2::' + type, 0);
  }
  const data = properties('AWS::EC2::LaunchTemplate', 'Template').LaunchTemplateData;
  expect(data).toMatchObject({
    InstanceType: 'c7g.2xlarge', Placement: { Tenancy: 'default' },
    ImageId: expect.stringContaining('arm64'), InstanceInitiatedShutdownBehavior: 'terminate',
    MetadataOptions: { HttpTokens: 'required', HttpPutResponseHopLimit: 1 },
    NetworkInterfaces: [{ AssociatePublicIpAddress: false, DeleteOnTermination: true, PrivateIpAddress: '10.87.0.10' }],
    BlockDeviceMappings: [{ Ebs: { VolumeType: 'gp3', VolumeSize: 64, Encrypted: true, DeleteOnTermination: true } }],
  });
  expect(data.InstanceMarketOptions).toBeUndefined();
  expect(data.IamInstanceProfile.Arn).toBeDefined();
  expect(properties('AWS::EC2::SecurityGroup', 'TestTraffic').SecurityGroupIngress).toBeUndefined();
  const boot = JSON.stringify(data.UserData);
  expect(boot.indexOf('shutdown -P +180')).toBeLessThan(boot.indexOf('dnf install'));
  expect(boot).toContain('trap finish EXIT');
});

test('the guest can only read input objects and publish results through an S3 gateway', () => {
  const role = properties('AWS::IAM::Role', 'TimingRole');
  expect(role.ManagedPolicyArns).toBeUndefined();
  expect(role.AssumeRolePolicyDocument.Statement[0].Principal.Service).toBe('ec2.amazonaws.com');
  const statements = properties('AWS::IAM::Policy', 'TimingRoleDefaultPolicy').PolicyDocument.Statement;
  expect(statements.map((s: any) => s.Action).sort()).toEqual(['s3:GetObject', 's3:PutObject']);
  for (const s of statements) {
    expect(JSON.stringify(s.Resource)).toContain(s.Action === 's3:GetObject' ? '/inputs/*' : '/results/*');
  }
  const endpoint = properties('AWS::EC2::VPCEndpoint');
  expect(endpoint.VpcEndpointType).toBe('Gateway');
  expect(endpoint.PolicyDocument.Statement).toHaveLength(3);
  for (const s of endpoint.PolicyDocument.Statement) {
    expect(s.Principal).toBe('*');
    expect(s.Action).toMatch(/^s3:(Get|Put)Object$/);
    if (!s.Condition) expect(JSON.stringify(s.Resource)).toContain('al2023-repos-');
    else expect(s.Condition.ArnEquals['aws:PrincipalArn']).toBeDefined();
  }
  const bucket = properties('AWS::S3::Bucket');
  expect(bucket.PublicAccessBlockConfiguration.BlockPublicPolicy).toBe(true);
  expect(bucket.LifecycleConfiguration.Rules).toEqual(expect.arrayContaining([
    expect.objectContaining({ Prefix: 'admission/', ExpirationInDays: 62 }),
    expect.objectContaining({ Prefix: 'results/', ExpirationInDays: 7 }),
  ]));
});

test('the two monthly budgets cover all six notification thresholds', () => {
  const budgets = Object.values(template.findResources('AWS::Budgets::Budget'));
  expect(budgets).toHaveLength(2);
  const alerts = [];
  for (const item of budgets) {
    expect(item.Properties.Budget).toMatchObject({BudgetType: 'COST', TimeUnit: 'MONTHLY',
      BudgetLimit: {Amount: 500, Unit: 'USD'}, CostFilters: {TagKeyValue: ['user:Purpose$polis-quiet-timing']}});
    for (const sub of item.Properties.NotificationsWithSubscribers) {
      alerts.push([sub.Notification.NotificationType, sub.Notification.Threshold]);
      expect(sub.Subscribers[0].SubscriptionType).toBe('SNS');
    }
  }
  expect(alerts.sort()).toEqual(['ACTUAL', 'FORECASTED'].flatMap(t => [50, 75, 90].map(n => [t, n])).sort());
  template.hasResourceProperties('AWS::Budgets::BudgetsAction', {ActionType: 'APPLY_IAM_POLICY',
    ApprovalModel: 'AUTOMATIC', NotificationType: 'ACTUAL', ActionThreshold: {Value: 100, Type: 'PERCENTAGE'}});
  expect(properties('AWS::Events::Rule').ScheduleExpression).toBe('rate(5 minutes)');
  template.hasResourceProperties('AWS::SNS::Subscription', {Protocol: 'email', Endpoint: {Ref: 'AlertEmail'}});
});

test('all launch templates terminate, delete their disks and carry the budget tag', () => {
  const items = Object.values(template.findResources('AWS::EC2::LaunchTemplate'));
  expect(items).toHaveLength(3);
  for (const item of items) {
    const d = item.Properties.LaunchTemplateData;
    expect(d.InstanceInitiatedShutdownBehavior).toBe('terminate');
    expect(d.BlockDeviceMappings[0].Ebs.DeleteOnTermination).toBe(true);
    for (const resource of ['volume', 'instance']) {
      expect(d.TagSpecifications).toContainEqual({ResourceType: resource, Tags: [{Key: 'Purpose', Value: 'polis-quiet-timing'}]});
    }
    expect(JSON.stringify(d.UserData)).toMatch(/shutdown -P \+(175|180)/);
  }
});

test('the launcher cannot create capacity or change admission or billing state', () => {
  const policy = properties('AWS::IAM::Policy', 'LauncherDefaultPolicy').PolicyDocument.Statement;
  const actions = policy.flatMap((s: any) => s.Action);
  expect(actions).toContain('lambda:InvokeFunction');
  expect(actions).not.toEqual(expect.arrayContaining(['ec2:CreateFleet']));
  expect(actions).not.toContain('ec2:RunInstances');
  expect(actions).not.toContain('lambda:PutFunctionConcurrency');
  const writable = policy.filter((s: any) => [s.Action].flat().includes('s3:PutObject'));
  expect(writable).toHaveLength(1);
  expect(JSON.stringify(writable[0].Resource)).toContain('inputs/*');
});
